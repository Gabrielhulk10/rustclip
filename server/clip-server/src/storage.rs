//! The copies live in a private S3-compatible bucket (Tigris, Backblaze B2...).
//! Videos never pass through this server: it only signs short-lived links.

use std::time::Duration;

use reqwest::{Method, Response, StatusCode, header};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use url::Url;

use crate::config::StorageConfig;
use crate::error::{Error, Result};
use crate::mp4;

/// The database waits 20 minutes before it removes an upload: keep this shorter.
const UPLOAD_LINK: Duration = Duration::from_secs(15 * 60);
const WATCH_LINK: Duration = Duration::from_secs(60 * 60);
const OWN_REQUEST: Duration = Duration::from_secs(5 * 60);
const MAX_MOOV: u64 = 16 * 1024 * 1024;

pub const VIDEO: &str = "video/mp4";

pub struct Storage {
    bucket: Bucket,
    credentials: Credentials,
    http: reqwest::Client,
}

fn failed(e: impl std::fmt::Display) -> Error {
    // Signed links carry a signature: the address must stay out of the log.
    tracing::warn!("storage: {e}");
    Error::Upstream("storage_unavailable")
}

impl Storage {
    pub fn new(config: &StorageConfig, http: reqwest::Client) -> Result<Self, String> {
        let bucket = Bucket::new(config.endpoint.clone(), UrlStyle::Path, config.bucket.clone(), config.region.clone())
            .map_err(|e| format!("S3_ENDPOINT: {e}"))?;
        Ok(Self { bucket, credentials: Credentials::new(&config.key, &config.secret), http })
    }

    /// Where viewers' browsers fetch files from, for the page's security policy.
    pub fn origin(&self) -> String {
        self.bucket.object_url("x").origin().ascii_serialization()
    }

    /// A link that accepts one file of exactly this size and type.
    pub fn upload_link(&self, key: &str, bytes: i64) -> Url {
        let mut put = self.bucket.put_object(Some(&self.credentials), key);
        put.headers_mut().insert("content-length", bytes.to_string());
        put.headers_mut().insert("content-type", VIDEO);
        put.sign(UPLOAD_LINK)
    }

    pub fn watch_link(&self, key: &str) -> Url {
        let mut get = self.bucket.get_object(Some(&self.credentials), key);
        get.query_mut().insert("response-content-type", VIDEO);
        get.query_mut().insert("response-content-disposition", "inline");
        get.sign(WATCH_LINK)
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Response> {
        request.send().await.map_err(|e| failed(e.without_url()))
    }

    pub async fn size(&self, key: &str) -> Result<Option<i64>> {
        let url = self.bucket.head_object(Some(&self.credentials), key).sign(OWN_REQUEST);
        let answer = self.send(self.http.request(Method::HEAD, url)).await?;
        match answer.status() {
            StatusCode::NOT_FOUND => Ok(None),
            s if s.is_success() => {
                let length = answer.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse().ok());
                length.map(Some).ok_or_else(|| failed("no size"))
            }
            s => Err(failed(s)),
        }
    }

    pub async fn copy(&self, from: &str, to: &str) -> Result<()> {
        let source = format!("/{}/{from}", self.bucket.name());
        let mut put = self.bucket.put_object(Some(&self.credentials), to);
        put.headers_mut().insert("x-amz-copy-source", source.clone());
        let url = put.sign(OWN_REQUEST);
        let request = self.http.put(url).header("x-amz-copy-source", source).header(header::CONTENT_LENGTH, 0);
        let answer = self.send(request.timeout(Duration::from_secs(120))).await?;
        let status = answer.status();
        // S3 can answer 200 and still report an error in the body.
        let body = answer.text().await.map_err(|e| failed(e.without_url()))?;
        if status.is_success() && !body.contains("<Error>") { Ok(()) } else { Err(failed(format!("copy {status}"))) }
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        let url = self.bucket.delete_object(Some(&self.credentials), key).sign(OWN_REQUEST);
        let status = self.send(self.http.delete(url)).await?.status();
        if status.is_success() || status == StatusCode::NOT_FOUND { Ok(()) } else { Err(failed(status)) }
    }

    /// Bytes `from..from + length`, which must be inside the file.
    async fn range(&self, key: &str, from: u64, length: u64) -> Result<Vec<u8>> {
        let url = self.bucket.get_object(Some(&self.credentials), key).sign(OWN_REQUEST);
        let range = format!("bytes={from}-{}", from + length - 1);
        let mut answer = self.send(self.http.get(url).header(header::RANGE, range)).await?;
        if answer.status() != StatusCode::PARTIAL_CONTENT {
            return Err(failed(format!("range {}", answer.status())));
        }
        let mut body = Vec::with_capacity(length as usize);
        while let Some(chunk) = answer.chunk().await.map_err(|e| failed(e.without_url()))? {
            if body.len() + chunk.len() > length as usize {
                return Err(failed("range too long"));
            }
            body.extend_from_slice(&chunk);
        }
        if body.len() == length as usize { Ok(body) } else { Err(failed("range too short")) }
    }

    /// Looks at the structure of an MP4 of `size` bytes. `Ok(None)`: not acceptable.
    pub async fn inspect(&self, key: &str, size: i64) -> Result<Option<mp4::Info>> {
        let size = size as u64;
        let (mut at, mut boxes, mut data, mut info) = (0, 0, false, None);
        while at < size {
            let left = size - at;
            if left < 8 || boxes == 32 {
                return Ok(None);
            }
            let Some(h) = mp4::header(&self.range(key, at, left.min(16)).await?) else { return Ok(None) };
            let length = if h.size == 0 { left } else { h.size };
            if length > left || (boxes == 0 && h.kind != *b"ftyp") {
                return Ok(None);
            }
            match &h.kind {
                b"moov" => {
                    let body = length - h.header;
                    if info.is_some() || body == 0 || body > MAX_MOOV {
                        return Ok(None);
                    }
                    info = mp4::inspect(&self.range(key, at + h.header, body).await?);
                    if info.is_none() {
                        return Ok(None);
                    }
                }
                b"mdat" => data = true,
                _ => {}
            }
            at += length;
            boxes += 1;
        }
        Ok(info.filter(|_| data))
    }
}
