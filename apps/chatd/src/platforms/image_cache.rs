use chat_core::media::ImageRequest;
use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

const CAPACITY: usize = chat_core::media::MAX_IMAGES_PER_TURN * chat_core::media::MAX_IMAGE_BYTES;
const TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Default)]
pub(crate) struct ImageCache {
    entries: VecDeque<Entry>,
    bytes: usize,
}

struct Entry {
    request: ImageRequest,
    bytes: Vec<u8>,
    expires: Instant,
}

impl ImageCache {
    pub(crate) fn get(&mut self, request: &ImageRequest) -> Option<Vec<u8>> {
        self.prune();
        let index = self
            .entries
            .iter()
            .position(|entry| &entry.request == request)?;
        let entry = self.entries.remove(index)?;
        let bytes = entry.bytes.clone();
        self.entries.push_back(entry);
        Some(bytes)
    }

    pub(crate) fn insert(&mut self, request: ImageRequest, bytes: Vec<u8>) {
        if bytes.len() > CAPACITY {
            return;
        }
        self.prune();
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.request == request)
            && let Some(old) = self.entries.remove(index)
        {
            self.bytes -= old.bytes.len();
        }
        while self.bytes + bytes.len() > CAPACITY {
            let Some(entry) = self.entries.pop_front() else {
                return;
            };
            self.bytes -= entry.bytes.len();
        }
        self.bytes += bytes.len();
        self.entries.push_back(Entry {
            request,
            bytes,
            expires: Instant::now() + TTL,
        });
    }

    fn prune(&mut self) {
        let now = Instant::now();
        self.entries.retain(|entry| {
            if entry.expires > now {
                return true;
            }
            self.bytes -= entry.bytes.len();
            false
        });
    }
}
