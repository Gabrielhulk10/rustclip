//! Steam, which still speaks OpenID 2.0. The checks below are the ones whose
//! absence let people in as somebody else on other sites.

use url::Url;

use super::{Identity, param};
use crate::App;
use crate::error::{Error, Result};

const NS: &str = "http://specs.openid.net/auth/2.0";
const SELECT: &str = "http://specs.openid.net/auth/2.0/identifier_select";

pub fn login_url(app: &App, return_to: &str) -> Result<Url> {
    Url::parse_with_params(
        &app.providers.steam,
        [
            ("openid.ns", NS),
            ("openid.mode", "checkid_setup"),
            ("openid.return_to", return_to),
            ("openid.realm", &app.config.public_url),
            ("openid.identity", SELECT),
            ("openid.claimed_id", SELECT),
        ],
    )
    .map_err(|e| Error::Internal(e.to_string()))
}

/// Everything that can be checked before asking Steam. Returns the SteamID.
fn check(endpoint: &str, return_to: &str, params: &[(String, String)]) -> Result<String> {
    let get = |name: &str| param(params, name);
    let signed: Vec<&str> = get("openid.signed")?.split(',').collect();
    let all_signed = ["op_endpoint", "claimed_id", "identity", "return_to", "response_nonce", "assoc_handle"]
        .iter()
        .all(|f| signed.contains(f));
    let claimed = get("openid.claimed_id")?;
    // return_to holds our one-time state: an old answer, or one made for another site, fails here.
    if get("openid.ns")? != NS
        || get("openid.mode")? != "id_res"
        || get("openid.op_endpoint")? != endpoint
        || get("openid.return_to")? != return_to
        || get("openid.identity")? != claimed
        || !all_signed
    {
        return Err(Error::Bad("bad_steam_answer"));
    }
    let id = ["https://steamcommunity.com/openid/id/", "http://steamcommunity.com/openid/id/"]
        .iter()
        .find_map(|prefix| claimed.strip_prefix(prefix))
        .filter(|id| id.len() == 17 && id.starts_with("7656119") && id.bytes().all(|b| b.is_ascii_digit()));
    id.map(str::to_owned).ok_or(Error::Bad("bad_steam_answer"))
}

pub async fn verify(app: &App, return_to: &str, params: &[(String, String)]) -> Result<Identity> {
    let id = check(&app.providers.steam, return_to, params)?;

    // Only Steam can say that the signature is its own. Always asked at the fixed
    // address, never at one found in the answer.
    let form: Vec<(&str, &str)> = params
        .iter()
        .filter(|(k, _)| k.starts_with("openid.") && k != "openid.mode")
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain([("openid.mode", "check_authentication")])
        .collect();
    let failed = |e: reqwest::Error| {
        tracing::warn!("steam: {}", e.without_url());
        Error::Upstream("steam_unavailable")
    };
    let answer = app.http.post(&app.providers.steam).form(&form).send().await.map_err(failed)?;
    let answer = answer.error_for_status().map_err(failed)?.text().await.map_err(failed)?;
    if !answer.lines().any(|line| line == "is_valid:true") {
        return Err(Error::Bad("bad_steam_answer"));
    }
    // Steam gives only the number. The person picks a name in the app.
    Ok(Identity { id, name: "Giocatore".into(), avatar_url: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    const END: &str = "https://steamcommunity.com/openid/login";
    const BACK: &str = "https://clip.example/v1/login/steam/callback?state=abc";

    fn answer() -> Vec<(String, String)> {
        let id = "https://steamcommunity.com/openid/id/76561197960287930";
        [
            ("openid.ns", NS),
            ("openid.mode", "id_res"),
            ("openid.op_endpoint", END),
            ("openid.claimed_id", id),
            ("openid.identity", id),
            ("openid.return_to", BACK),
            ("openid.signed", "signed,op_endpoint,claimed_id,identity,return_to,response_nonce,assoc_handle"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .to_vec()
    }

    #[test]
    fn every_forged_field_is_refused() {
        assert_eq!(check(END, BACK, &answer()).unwrap(), "76561197960287930");
        for (field, value) in [
            ("openid.mode", "cancel"),
            ("openid.op_endpoint", "https://evil.example/openid/login"),
            ("openid.claimed_id", "https://steamcommunity.com/openid/id/76561197960287931"),
            ("openid.return_to", "https://clip.example/v1/login/steam/callback?state=old"),
            ("openid.signed", "signed,op_endpoint,return_to,response_nonce,assoc_handle"),
        ] {
            let mut forged = answer();
            forged.iter_mut().find(|p| p.0 == field).unwrap().1 = value.into();
            assert!(check(END, BACK, &forged).is_err(), "{field}");
        }
        for id in [
            "https://steamcommunity.com.evil.example/openid/id/76561197960287930",
            "https://evil.example/https://steamcommunity.com/openid/id/76561197960287930",
            "https://steamcommunity.com/openid/id/76561197960287930/../1",
        ] {
            let mut forged = answer();
            for p in forged.iter_mut().filter(|p| p.0 == "openid.claimed_id" || p.0 == "openid.identity") {
                p.1 = id.into();
            }
            assert!(check(END, BACK, &forged).is_err(), "{id}");
        }
    }
}
