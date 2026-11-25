//! The network side of emotes: provider lists and image bytes, run on the shared tokio
//! runtime. Everything here returns plain data; the main loop does the rest.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::{
    EmoteSet, parse_bttv_channel, parse_bttv_global, parse_ffz_channel, parse_ffz_global,
    parse_seventv,
};

/// Emote images larger than this are refused (the biggest real one seen is 290 KB).
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub struct Fetcher {
    http: reqwest::Client,
}

/// Lists fetched for a channel or for the globals.
#[derive(Debug, Default)]
pub struct Fetched {
    /// In the order they win.
    pub sets: Vec<Arc<EmoteSet>>,
    /// At least one provider could not be reached; ask again later.
    pub failed: bool,
}

enum Reply {
    Ok(Value),
    NotFound,
    Failed,
}

impl Default for Fetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Fetcher {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("admiral/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Fetcher { http }
    }

    async fn json(&self, url: &str) -> Reply {
        let response = match self.http.get(url).send().await {
            Ok(response) => response,
            Err(_) => return Reply::Failed,
        };
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Reply::NotFound;
        }
        let response = match response.error_for_status() {
            Ok(response) => response,
            Err(_) => return Reply::Failed,
        };
        match response.json::<Value>().await {
            Ok(value) => Reply::Ok(value),
            Err(_) => Reply::Failed,
        }
    }

    /// The bytes of an emote image.
    pub async fn image(&self, url: &str) -> Option<Vec<u8>> {
        let response = self
            .http
            .get(url)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let bytes = response.bytes().await.ok()?;
        (bytes.len() <= MAX_IMAGE_BYTES).then(|| bytes.to_vec())
    }

    /// Channel sets in the order they win: 7TV channel, BTTV channel, BTTV shared,
    /// FFZ channel (TODO 5).
    pub async fn channel(&self, channel_id: &str) -> Fetched {
        let seventv_url = format!("https://7tv.io/v3/users/twitch/{channel_id}");
        let bttv_url = format!("https://api.betterttv.net/3/cached/users/twitch/{channel_id}");
        let ffz_url = format!("https://api.frankerfacez.com/v1/room/id/{channel_id}");
        let (seventv, bttv, ffz) = tokio::join!(
            self.json(&seventv_url),
            self.json(&bttv_url),
            self.json(&ffz_url),
        );
        let mut fetched = Fetched::default();
        if let Reply::Ok(value) = &seventv {
            fetched
                .sets
                .push(Arc::new(EmoteSet::new(parse_seventv(value))));
        }
        if let Reply::Ok(value) = &bttv {
            let (own, shared) = parse_bttv_channel(value);
            fetched.sets.push(Arc::new(EmoteSet::new(own)));
            fetched.sets.push(Arc::new(EmoteSet::new(shared)));
        }
        if let Reply::Ok(value) = &ffz {
            fetched
                .sets
                .push(Arc::new(EmoteSet::new(parse_ffz_channel(value))));
        }
        fetched.failed = [seventv, bttv, ffz]
            .iter()
            .any(|reply| matches!(reply, Reply::Failed));
        fetched
    }

    /// The global sets in the order they win: 7TV, BTTV, FFZ.
    pub async fn globals() -> Fetched {
        let fetcher = Fetcher::new();
        let (seventv, bttv, ffz) = tokio::join!(
            fetcher.json("https://7tv.io/v3/emote-sets/global"),
            fetcher.json("https://api.betterttv.net/3/cached/emotes/global"),
            fetcher.json("https://api.frankerfacez.com/v1/set/global"),
        );
        let mut fetched = Fetched::default();
        if let Reply::Ok(value) = &seventv {
            fetched
                .sets
                .push(Arc::new(EmoteSet::new(parse_seventv(value))));
        }
        if let Reply::Ok(value) = &bttv {
            fetched
                .sets
                .push(Arc::new(EmoteSet::new(parse_bttv_global(value))));
        }
        if let Reply::Ok(value) = &ffz {
            fetched
                .sets
                .push(Arc::new(EmoteSet::new(parse_ffz_global(value))));
        }
        fetched.failed = [seventv, bttv, ffz]
            .iter()
            .any(|reply| matches!(reply, Reply::Failed));
        fetched
    }
}
