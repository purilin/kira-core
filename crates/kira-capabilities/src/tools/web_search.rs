use chat_core::turn::ActionStatus;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

pub const ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const TTL: Duration = Duration::from_secs(300);

pub struct WebSearch {
    http: std::sync::LazyLock<Option<reqwest::Client>>,
    key: reqwest::header::HeaderValue,
    stored: bool,
    // Last real provider response for this credential only. Never retain the query here.
    last_check: Mutex<Option<(i64, &'static str)>>,
    cache: Mutex<HashMap<String, (Instant, serde_json::Value)>>,
}

#[derive(Deserialize)]
struct Results {
    web: Option<WebResults>,
}

#[derive(Deserialize)]
struct WebResults {
    results: Vec<Hit>,
}

#[derive(Deserialize)]
struct Hit {
    title: String,
    url: String,
    description: Option<String>,
}

pub enum SearchSource<'a> {
    Action(i64),
    Research(&'a chat_core::inbox::behavior::Job),
}

impl WebSearch {
    pub fn is_stored(&self) -> bool {
        self.stored
    }

    pub fn last_check(&self) -> Option<(i64, &'static str)> {
        *self.last_check.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn new(saved: Option<String>) -> Option<Self> {
        let stored = saved.is_some();
        let secret = saved.or_else(|| std::env::var("BRAVE_SEARCH_API_KEY").ok())?;
        let mut key = reqwest::header::HeaderValue::from_str(secret.trim()).ok()?;
        if key.is_empty() {
            return None;
        }
        key.set_sensitive(true);
        let http: std::sync::LazyLock<Option<reqwest::Client>> = std::sync::LazyLock::new(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(8))
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()
                .ok()
        });
        Some(Self {
            http,
            key,
            stored,
            last_check: Default::default(),
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub async fn run(
        &self,
        inbox: &chat_core::inbox::Inbox,
        source: SearchSource<'_>,
        query: &str,
    ) -> ActionStatus {
        let reject = |code| ActionStatus::RejectedWith(json!({"code":code}));
        if let Some((_, data)) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(query)
            .filter(|(at, _)| at.elapsed() < TTL)
        {
            return ActionStatus::SucceededWith(data.clone());
        }
        if self.http.is_none() {
            return reject("search_unavailable");
        }
        let day = chat_core::clock::utc_today();
        let reservation = match source {
            SearchSource::Action(id) => inbox.reserve_search(id, &day).await,
            SearchSource::Research(job) => inbox.reserve_intent_search(job, &day).await,
        };
        match reservation {
            Ok(true) => {}
            Ok(false) => return reject("search_limit"),
            Err(_) => return reject("search_storage"),
        }
        enum OwnedSource {
            Action(i64),
            Research(i64, i64),
        }
        struct SearchQuotaGuard {
            inbox: chat_core::inbox::Inbox,
            source: Option<OwnedSource>,
        }
        impl Drop for SearchQuotaGuard {
            fn drop(&mut self) {
                if let Some(source) = self.source.take() {
                    let inbox = self.inbox.clone();
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            match source {
                                OwnedSource::Action(id) => {
                                    let _ = inbox.release_search(id).await;
                                }
                                OwnedSource::Research(id, rev) => {
                                    let _ = inbox.release_intent_search_key(id, rev).await;
                                }
                            }
                        });
                    }
                }
            }
        }
        let mut guard = SearchQuotaGuard {
            inbox: inbox.clone(),
            source: Some(match source {
                SearchSource::Action(id) => OwnedSource::Action(id),
                SearchSource::Research(job) => OwnedSource::Research(job.id, job.revision),
            }),
        };
        let data = match self.checked_request(ENDPOINT, query).await {
            Ok(data) => {
                guard.source = None;
                data
            }
            Err(code) => {
                match source {
                    SearchSource::Action(id) => {
                        let _ = inbox.release_search(id).await;
                    }
                    SearchSource::Research(job) => {
                        let _ = inbox.release_intent_search(job).await;
                    }
                }
                guard.source = None;
                return reject(code);
            }
        };
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, (at, _)| at.elapsed() < TTL);
        if cache.len() < 128 {
            cache.insert(query.to_owned(), (Instant::now(), data.clone()));
        }
        ActionStatus::SucceededWith(data)
    }
    async fn checked_request(
        &self,
        endpoint: &str,
        query: &str,
    ) -> Result<serde_json::Value, &'static str> {
        let result = self.request(endpoint, query).await;
        *self.last_check.lock().unwrap_or_else(|e| e.into_inner()) = Some((
            chat_core::clock::now_secs(),
            result.as_ref().map(|_| "ok").unwrap_or_else(|code| *code),
        ));
        result
    }

    async fn request(
        &self,
        endpoint: &str,
        query: &str,
    ) -> Result<serde_json::Value, &'static str> {
        let mut url = reqwest::Url::parse(endpoint).map_err(|_| "search_unavailable")?;
        url.query_pairs_mut()
            .append_pair("q", query)
            .append_pair("count", "5");
        let Ok(response) = self
            .http
            .as_ref()
            .ok_or("search_unavailable")?
            .get(url)
            .header("X-Subscription-Token", self.key.clone())
            .send()
            .await
        else {
            return Err("search_unavailable");
        };
        if matches!(response.status().as_u16(), 401 | 403) {
            return Err("search_unauthorized");
        }
        if response.status().as_u16() == 429 {
            return Err("search_rate_limited");
        }
        if !response.status().is_success() {
            return Err("search_unavailable");
        }
        let mut response = response;
        let mut bytes = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if bytes.len() + chunk.len() <= 256 * 1024 => {
                    bytes.extend_from_slice(&chunk)
                }
                Ok(None) => break,
                _ => return Err("search_unavailable"),
            }
        }
        let Ok(data) = serde_json::from_slice::<Results>(&bytes) else {
            return Err("search_invalid_result");
        };
        let results: Vec<_> = data.web.into_iter().flat_map(|web| web.results).filter_map(|hit| {
            let url = reqwest::Url::parse(&hit.url).ok()?;
            if !matches!(url.scheme(), "http" | "https") || hit.url.len() > 1024 { return None; }
            Some(json!({"title":clip(&hit.title, 128),"url":hit.url,"snippet":clip(hit.description.as_deref().unwrap_or_default(), 256)}))
        }).take(5).collect();
        Ok(json!({"source":"search_snippets","results":results}))
    }
}

fn clip(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(text.len().min(max))]
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router, extract::Query, http::HeaderMap, response::IntoResponse, routing::get,
    };

    #[tokio::test]
    async fn sends_encoded_query_and_limits_results_to_public_links() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let router = Router::new().route(
            "/",
            get(
                |Query(params): Query<HashMap<String, String>>, headers: HeaderMap| async move {
                    assert_eq!(headers["X-Subscription-Token"], "test-key");
                    if params["q"] == "rate" {
                        return axum::http::StatusCode::TOO_MANY_REQUESTS.into_response();
                    }
                    assert_eq!(params["q"], "陶杯 & 茶");
                    assert_eq!(params["count"], "5");
                    Json(json!({"web":{"results":[
                        {"title":"杯","url":"https://example.org/","description":"摘要"},
                        {"title":"invalid","url":"file:///etc/hosts"}
                    ]}}))
                    .into_response()
                },
            ),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let search = WebSearch::new(Some("test-key".to_owned())).unwrap();
        assert!(search.key.is_sensitive());
        let result = search
            .checked_request(&endpoint, "陶杯 & 茶")
            .await
            .unwrap();
        assert_eq!(
            result["results"],
            json!([{"title":"杯","url":"https://example.org/","snippet":"摘要"}])
        );
        assert_eq!(
            search.checked_request(&endpoint, "rate").await,
            Err("search_rate_limited")
        );
        assert_eq!(
            search.last_check.lock().unwrap().unwrap().1,
            "search_rate_limited"
        );
        server.abort();
    }
}
