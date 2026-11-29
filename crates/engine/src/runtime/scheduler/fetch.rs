//! One FIFO pipeline window: BODY requests on a pooled connection, with
//! fill-server fallback for articles the first server does not have.

use nntp::{ArticleRef, Pool};
use std::sync::Arc;
use store::SegmentRow;

pub(super) struct Transfer {
    pub(super) segment: SegmentRow,
    pub(super) generation: u64,
    pub(super) limit: usize,
    pub(super) cached: Option<Vec<u8>>,
}

pub(super) struct TransferReply {
    pub(super) segment: SegmentRow,
    pub(super) generation: u64,
    pub(super) result: Result<(i64, Vec<u8>), nntp::Error>,
}

pub(in crate::runtime) struct WindowResult(pub(super) Vec<TransferReply>);

pub(super) async fn fetch_window(pools: Vec<Arc<Pool>>, transfers: Vec<Transfer>) -> WindowResult {
    let mut pending = Vec::new();
    let mut output = Vec::with_capacity(transfers.len());
    for transfer in transfers {
        if let Some(bytes) = transfer.cached {
            output.push(TransferReply {
                segment: transfer.segment,
                generation: transfer.generation,
                result: Ok((0, bytes)),
            });
        } else {
            pending.push(transfer);
        }
    }
    for pool in pools {
        if pending.is_empty() {
            break;
        }
        let ids = pending
            .iter()
            .map(|transfer| ArticleRef::MessageId(transfer.segment.message_id.clone()))
            .collect::<Vec<_>>();
        let limits = pending
            .iter()
            .map(|transfer| transfer.limit)
            .collect::<Vec<_>>();
        let replies = match pool.body_many_limited(&ids, &limits).await {
            Ok(replies) => replies,
            Err(error) => {
                let message = error.to_string();
                for transfer in pending.drain(..) {
                    output.push(TransferReply {
                        segment: transfer.segment,
                        generation: transfer.generation,
                        result: Err(nntp::Error::Connect(message.clone())),
                    });
                }
                break;
            }
        };
        let mut missing = Vec::new();
        for (transfer, reply) in pending.drain(..).zip(replies) {
            match reply {
                Err(nntp::Error::Missing) => missing.push(transfer),
                result => output.push(TransferReply {
                    segment: transfer.segment,
                    generation: transfer.generation,
                    result: result.map(|bytes| (pool.server_id(), bytes)),
                }),
            }
        }
        pending = missing;
    }
    for transfer in pending {
        output.push(TransferReply {
            segment: transfer.segment,
            generation: transfer.generation,
            result: Err(nntp::Error::Missing),
        });
    }
    WindowResult(output)
}
