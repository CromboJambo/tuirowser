//! Microsoft Graph API backend (feature = "graph").
//!
//! The same role [`crate::obscura`] plays for JS-capable pages: an alternate
//! fetch backend for when the resource is a structured API rather than a web
//! page. Graph resources (Teams chats, messages, meetings, transcripts) are
//! fetched as JSON/text and rendered to markdown — tuirowser's native format.
//!
//! Deliberately dependency-light: reqwest + serde_json are already required
//! deps of this crate, so the `graph` feature adds no new dependencies.
//! (The generated `graph-rs-sdk` remains a possible future add-on; it is not
//! needed for the endpoint subset used here.)
//!
//! ## Usage
//!
//! ```ignore
//! use tuirowser_fetch::graph::{GraphBackend, GraphConfig};
//!
//! let backend = GraphBackend::new("ACCESS_TOKEN".to_string(), GraphConfig::default());
//! let md = backend.chats_markdown().await?;
//! ```

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// Default Microsoft Graph v1.0 base URL.
pub const DEFAULT_GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";

/// Configuration for the Graph backend.
#[derive(Debug, Clone)]
pub struct GraphConfig {
    /// Base URL of the Graph API.
    pub base_url: String,
    /// Request timeout in seconds.
    pub timeout_secs: u64,
}

impl Default for GraphConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_GRAPH_BASE.to_string(),
            timeout_secs: 30,
        }
    }
}

/// Percent-encode a single path segment (chat/channel/meeting ids contain `:` etc).
fn seg(id: &str) -> String {
    urlencoding::encode(id).into_owned()
}

/// Strip HTML tags and unescape basic entities (Graph message bodies are html).
pub fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .trim()
        .to_string()
}

/// Authenticated Microsoft Graph backend.
pub struct GraphBackend {
    http: reqwest::Client,
    token: String,
    config: GraphConfig,
}

impl GraphBackend {
    /// Create a backend with a bearer token (delegated scope from OAuth).
    pub fn new(token: impl Into<String>, config: GraphConfig) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("tuirowser/graph-backend")
            .timeout(std::time::Duration::from_secs(config.timeout_secs))
            .build()
            .expect("reqwest client");
        Self {
            http,
            token: token.into(),
            config,
        }
    }

    async fn get(&self, path: &str) -> Result<reqwest::Response> {
        let url = format!("{}{}", self.config.base_url, path);
        tracing::debug!(%url, "graph GET");
        let resp = self
            .http
            .get(&url)
            .bearer_auth(&self.token)
            .send()
            .await
            .context("graph request failed")?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            bail!("graph API returned 401 — token expired or scopes insufficient");
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let snippet: String = body.chars().take(200).collect();
            bail!("graph API error {status}: {snippet}");
        }
        Ok(resp)
    }

    /// GET a Graph path and parse the response as JSON.
    pub async fn fetch_json(&self, path: &str) -> Result<Value> {
        let resp = self.get(path).await?;
        resp.json().await.context("parsing graph JSON")
    }

    /// GET a Graph path and return the raw body (e.g. transcript VTT).
    pub async fn fetch_text(&self, path: &str) -> Result<String> {
        let resp = self.get(path).await?;
        resp.text().await.context("reading graph response")
    }

    /// Fetch the `value` array of a collection path.
    async fn fetch_collection(&self, path: &str) -> Result<Vec<Value>> {
        let v = self.fetch_json(path).await?;
        Ok(v.get("value")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// Render the user's chats as a markdown list.
    pub async fn chats_markdown(&self) -> Result<String> {
        let path = "/chats?$select=id,topic,chatType&$top=50&$orderby=lastUpdatedDateTime%20desc";
        let chats = self.fetch_collection(path).await?;
        let mut md = String::from("# Chats\n\n");
        if chats.is_empty() {
            md.push_str("_No chats._\n");
            return Ok(md);
        }
        for c in &chats {
            let topic = c["topic"].as_str().unwrap_or("(no topic)");
            let kind = c["chatType"].as_str().unwrap_or("?");
            let id = c["id"].as_str().unwrap_or("?");
            md.push_str(&format!("- **{topic}** ({kind}) — `{id}`\n"));
        }
        Ok(md)
    }

    /// Render messages of one chat as markdown (newest last).
    pub async fn chat_messages_markdown(&self, chat_id: &str) -> Result<String> {
        let path = format!(
            "/chats/{}/messages?$top=50&$orderby=createdDateTime%20asc",
            seg(chat_id)
        );
        let messages = self.fetch_collection(&path).await?;
        let mut md = format!("# Chat `{chat_id}`\n\n");
        if messages.is_empty() {
            md.push_str("_No messages._\n");
            return Ok(md);
        }
        for m in &messages {
            let author = m["from"]["user"]["displayName"].as_str().unwrap_or("?");
            let ts = m["createdDateTime"].as_str().unwrap_or("");
            let body = m["body"]["content"]
                .as_str()
                .map(strip_html)
                .unwrap_or_default();
            md.push_str(&format!("**{author}** _{ts}_\n\n{body}\n\n---\n\n"));
        }
        Ok(md)
    }

    /// Render upcoming meetings as markdown.
    pub async fn meetings_markdown(&self) -> Result<String> {
        let path = "/me/onlineMeetings?$top=20&$orderby=startDateTime%20asc";
        let meetings = self.fetch_collection(path).await?;
        let mut md = String::from("# Meetings\n\n");
        if meetings.is_empty() {
            md.push_str("_No meetings._\n");
            return Ok(md);
        }
        for m in &meetings {
            let subject = m["subject"].as_str().unwrap_or("(no subject)");
            let start = m["startDateTime"].as_str().unwrap_or("?");
            let join = m["joinUrl"].as_str();
            match join {
                Some(url) => md.push_str(&format!("- **{subject}** — {start} — [join]({url})\n")),
                None => md.push_str(&format!("- **{subject}** — {start}\n")),
            }
        }
        Ok(md)
    }

    /// Fetch a meeting transcript as WebVTT text.
    pub async fn transcript_vtt(&self, meeting_id: &str, transcript_id: &str) -> Result<String> {
        let path = format!(
            "/me/onlineMeetings/{}/transcripts/{}?$format=text/vtt",
            seg(meeting_id),
            seg(transcript_id)
        );
        self.fetch_text(&path).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_works() {
        assert_eq!(strip_html("<p>hi <b>there</b></p>"), "hi there");
        assert_eq!(strip_html("a &amp; b"), "a & b");
        assert_eq!(strip_html(""), "");
    }

    #[test]
    fn seg_encodes_ids() {
        assert_eq!(seg("19:abc~def"), "19%3Aabc~def");
    }

    #[test]
    fn config_defaults() {
        let cfg = GraphConfig::default();
        assert_eq!(cfg.base_url, DEFAULT_GRAPH_BASE);
        assert_eq!(cfg.timeout_secs, 30);
    }
}
