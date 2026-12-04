// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;

use crate::post::{Post, parse_x_datetime};
use crate::{debug, warn};

const X_API_BASE: &str = "https://api.x.com/2";
const MAX_PAGES: usize = 10;

pub trait PostSource {
    fn user_id(&self, username: &str) -> Result<String>;
    fn posts(
        &self,
        user_id: &str,
        since_id: Option<&str>,
        start_time: Option<DateTime<Utc>>,
    ) -> Result<Vec<Post>>;
}

pub struct XClient {
    agent: ureq::Agent,
    bearer_token: String,
}

impl XClient {
    pub fn new(bearer_token: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .user_agent(concat!("tokensonar/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            agent,
            bearer_token: bearer_token.to_string(),
        }
    }

    fn get(&self, path: &str, params: &[(&str, String)]) -> Result<Value> {
        debug!("GET {path} {params:?}");
        let mut response = self
            .agent
            .get(format!("{X_API_BASE}{path}"))
            .header("Authorization", format!("Bearer {}", self.bearer_token))
            .query_pairs(params.iter().map(|(k, v)| (*k, v.as_str())))
            .call()
            .map_err(|e| anyhow!("connecting to X API failed: {e}"))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|e| anyhow!("reading X API response failed: {e}"))?;
        if status >= 400 {
            bail!("X API HTTP {status}: {}", error_detail(&body));
        }
        let payload: Value =
            serde_json::from_str(&body).context("X API returned invalid JSON")?;
        let has_data = payload.get("data").is_some_and(|d| !d.is_null());
        if let Some(errors) = payload.get("errors")
            && !has_data
            && errors.as_array().is_some_and(|e| !e.is_empty())
        {
            bail!("X API error: {errors}");
        }
        Ok(payload)
    }
}

fn error_detail(body: &str) -> String {
    let Ok(detail) = serde_json::from_str::<Value>(body) else {
        return body.to_string();
    };
    ["detail", "title"]
        .iter()
        .find_map(|key| detail.get(*key).and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| body.to_string())
}

/// Returns the posts on one timeline page and the token for the next page.
pub fn parse_page(payload: &Value) -> Result<(Vec<Post>, Option<String>)> {
    let mut posts = Vec::new();
    for item in payload
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = match item.get("id") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => bail!("X API returned a post without id: {item}"),
        };
        let Some(created_at) = item.get("created_at").and_then(Value::as_str) else {
            warn!("skipping post {id} without created_at");
            continue;
        };
        let text = item
            .pointer("/note_tweet/text")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .or_else(|| item.get("text").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        posts.push(Post {
            id,
            text,
            created_at: parse_x_datetime(created_at)?,
        });
    }
    let next = payload
        .pointer("/meta/next_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    Ok((posts, next))
}

impl PostSource for XClient {
    fn user_id(&self, username: &str) -> Result<String> {
        let payload = self.get(&format!("/users/by/username/{username}"), &[])?;
        match payload.pointer("/data/id") {
            Some(Value::String(s)) => Ok(s.clone()),
            Some(Value::Number(n)) => Ok(n.to_string()),
            _ => bail!("X API returned no user id for @{username}"),
        }
    }

    fn posts(
        &self,
        user_id: &str,
        since_id: Option<&str>,
        start_time: Option<DateTime<Utc>>,
    ) -> Result<Vec<Post>> {
        let mut params = vec![
            ("max_results", "100".to_string()),
            ("exclude", "retweets".to_string()),
            ("tweet.fields", "created_at,note_tweet".to_string()),
        ];
        if let Some(since_id) = since_id {
            params.push(("since_id", since_id.to_string()));
        } else if let Some(start) = start_time {
            params.push((
                "start_time",
                start.to_rfc3339_opts(SecondsFormat::Secs, true),
            ));
        }

        let mut posts = Vec::new();
        for _ in 0..MAX_PAGES {
            let payload = self.get(&format!("/users/{user_id}/tweets"), &params)?;
            let (page, next) = parse_page(&payload)?;
            debug!("page returned {} posts", page.len());
            posts.extend(page);
            let Some(next) = next else {
                return Ok(posts);
            };
            params.retain(|(k, _)| *k != "pagination_token");
            params.push(("pagination_token", next));
        }
        // Pages run newest first, so what is left is older and the cursor
        // moves past it.
        warn!("reached {MAX_PAGES} pages; older posts beyond them are skipped");
        Ok(posts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uses_long_post_text() {
        let payload = json!({
            "data": [{
                "id": "123",
                "text": "truncated",
                "note_tweet": {"text": "Full Codex usage limits reset text"},
                "created_at": "2026-08-24T01:02:03.000Z"
            }],
            "meta": {}
        });
        let (posts, next) = parse_page(&payload).unwrap();
        assert_eq!(posts[0].text, "Full Codex usage limits reset text");
        assert_eq!(next, None);
    }

    #[test]
    fn skips_post_without_created_at_and_reads_next_token() {
        let payload = json!({
            "data": [
                {"id": "1", "text": "no time"},
                {"id": "2", "text": "short", "created_at": "2026-08-24T01:02:03Z"}
            ],
            "meta": {"next_token": "abc"}
        });
        let (posts, next) = parse_page(&payload).unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].id, "2");
        assert_eq!(posts[0].text, "short");
        assert_eq!(next.as_deref(), Some("abc"));
    }

    #[test]
    fn empty_page_has_no_posts() {
        let (posts, next) = parse_page(&json!({"meta": {"result_count": 0}})).unwrap();
        assert!(posts.is_empty() && next.is_none());
    }

    #[test]
    fn error_detail_prefers_detail_then_title() {
        assert_eq!(
            error_detail(r#"{"title":"Unauthorized","detail":"bad token"}"#),
            "bad token"
        );
        assert_eq!(
            error_detail(r#"{"title":"Too Many Requests"}"#),
            "Too Many Requests"
        );
        assert_eq!(error_detail("plain"), "plain");
    }
}
