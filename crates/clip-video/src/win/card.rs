//! Reads how long each part of the graphics card has worked, as the Task Manager does.

use std::ffi::c_void;

use windows::Wdk::Graphics::Direct3D::*;
use windows::Win32::Foundation::{HANDLE, LUID};
use windows::Win32::System::Threading::GetCurrentProcess;

use super::device::text;
use crate::load::Worked;

/// More than any card has. Keeps a wrong answer from making a long list.
const MAX_PARTS: u32 = 64;

pub struct Card {
    luid: LUID,
    parts: u32,
}

impl Card {
    /// With the name of each part. Both are empty if Windows does not answer.
    pub fn open(luid: [u8; 8]) -> (Self, Vec<String>) {
        let [a, b, c, d, e, f, g, h] = luid;
        let luid = LUID { LowPart: u32::from_ne_bytes([a, b, c, d]), HighPart: i32::from_ne_bytes([e, f, g, h]) };
        let parts = ask(luid, D3DKMT_QUERYSTATISTICS_ADAPTER, HANDLE::default(), 0)
            // SAFETY: the answer to this question is this member.
            .map_or(0, |r| unsafe { r.AdapterInformation.NodeCount.min(MAX_PARTS) });
        let card = Self { luid, parts };
        let names = card.names();
        (card, names)
    }

    pub fn worked(&self) -> Vec<Worked> {
        // SAFETY: a constant that stands for this process. It does not have to be closed.
        let me = unsafe { GetCurrentProcess() };
        let read = |part| {
            let all = ask(self.luid, D3DKMT_QUERYSTATISTICS_NODE, HANDLE::default(), part)
                // SAFETY: the answer to this question is this member.
                .map_or(0, |r| unsafe { r.NodeInformation.GlobalInformation.RunningTime });
            let ours = ask(self.luid, D3DKMT_QUERYSTATISTICS_PROCESS_NODE, me, part)
                // SAFETY: as above.
                .map_or(0, |r| unsafe { r.ProcessNodeInformation.RunningTime });
            (all, ours)
        };
        (0..self.parts).map(read).collect()
    }

    fn names(&self) -> Vec<String> {
        let mut open = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: self.luid, hAdapter: 0 };
        // SAFETY: the structure lives through the call.
        let opened = self.parts > 0 && unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_ok();
        let names = (0..self.parts).map(|part| {
            let mut data = D3DKMT_NODEMETADATA { NodeOrdinalAndAdapterIndex: part, ..Default::default() };
            let mut query = D3DKMT_QUERYADAPTERINFO {
                hAdapter: open.hAdapter,
                Type: KMTQAITYPE_NODEMETADATA,
                pPrivateDriverData: (&raw mut data).cast::<c_void>(),
                PrivateDriverDataSize: size_of_val(&data) as u32,
            };
            // SAFETY: the buffer is the structure this question fills, with its size.
            let known = opened && unsafe { D3DKMTQueryAdapterInfo(&mut query) }.is_ok();
            // The structure has no alignment, so its fields are copied out.
            let (kind, name) = (data.NodeData.EngineType, data.NodeData.FriendlyName);
            match kind {
                _ if !known => format!("part {part}"),
                DXGK_ENGINE_TYPE_3D => "3d".into(),
                DXGK_ENGINE_TYPE_VIDEO_DECODE => "decoder".into(),
                DXGK_ENGINE_TYPE_VIDEO_ENCODE => "encoder".into(),
                DXGK_ENGINE_TYPE_VIDEO_PROCESSING => "video".into(),
                DXGK_ENGINE_TYPE_COPY => "copy".into(),
                // The name that the driver gives it, such as "Compute 0".
                _ => text(&name).to_lowercase(),
            }
        });
        let names = names.collect();
        if opened {
            // SAFETY: opened above and not used any more.
            let _ = unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: open.hAdapter }) };
        }
        names
    }
}

fn ask(
    luid: LUID,
    question: D3DKMT_QUERYSTATISTICS_TYPE,
    process: HANDLE,
    part: u32,
) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
    let mut query = D3DKMT_QUERYSTATISTICS {
        Type: question,
        AdapterLuid: luid,
        hProcess: process,
        Anonymous: D3DKMT_QUERYSTATISTICS_0 { QueryNode: D3DKMT_QUERYSTATISTICS_QUERY_NODE { NodeId: part } },
        ..Default::default()
    };
    // SAFETY: the structure lives through the call. Windows writes the answer in it, although the binding says `const`.
    let answer = unsafe { D3DKMTQueryStatistics(&raw mut query) };
    answer.is_ok().then_some(query.QueryResult)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_that_does_not_exist_has_no_parts() {
        let (card, names) = Card::open([0xff; 8]);
        assert!(names.is_empty() && card.worked().is_empty());
    }
}
