use crate::app::FeedUpdate;
use crate::config::Feed as FeedConfig;
use feed_rs::parser;
use reqwest::{Client, Error as ReqError};
use std::time::Duration;
use tokio::sync::mpsc;

/// Shared HTTP client configured with a 30-second timeout.
/// `reqwest::Client` is cheaply cloneable (it wraps an `Arc` internally).
pub const USER_AGENT: &str = concat!("shinbun/", env!("CARGO_PKG_VERSION"), " (RSS reader)");

#[cfg(not(target_os = "android"))]
pub fn build_client() -> Client {
  Client::builder()
    .user_agent(USER_AGENT)
    .timeout(Duration::from_secs(30))
    .build()
    .unwrap_or_default()
}

/// reqwest's default rustls backend defers certificate verification to
/// rustls-platform-verifier, which requires a JavaVM to initialize and
/// panics in a headless Termux process. Supply our own rustls config backed
/// by Mozilla's root store so reqwest never touches the platform verifier.
#[cfg(target_os = "android")]
pub fn build_client() -> Client {
  let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
  let mut roots = rustls::RootCertStore::empty();
  roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
  let tls_config = rustls::ClientConfig::builder()
    .with_root_certificates(roots)
    .with_no_client_auth();
  Client::builder()
    .user_agent(USER_AGENT)
    .timeout(Duration::from_secs(30))
    .use_preconfigured_tls(tls_config)
    .build()
    .expect("failed to build HTTP client with preconfigured TLS")
}

#[derive(Debug, Clone)]
pub struct Feed {
  pub url: String,
  pub title: String,
  pub entries: Vec<FeedEntry>,
  pub tags: Option<Vec<String>>,
  /// Removed from `feeds.toml` but kept in the cache for its favourites.
  pub archived: bool,
}

// ─── Entry ────────────────────────────────────────────────────────────────────

/// Identifies an entry across refreshes, matching the unique index in the cache.
/// Unlike a list position it stays valid when entries are added or removed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntryKey {
  pub feed_url: String,
  pub title: String,
  pub published: Option<String>,
}

impl EntryKey {
  pub fn new(feed_url: &str, entry: &FeedEntry) -> Self {
    Self {
      feed_url: feed_url.to_string(),
      title: entry.title.clone(),
      published: entry.published.clone(),
    }
  }

  pub fn matches(&self, feed_url: &str, entry: &FeedEntry) -> bool {
    self.feed_url == feed_url && self.title == entry.title && self.published == entry.published
  }
}

#[derive(Debug, Clone, Default)]
pub struct FeedEntry {
  pub title: String,
  pub published: Option<String>,
  pub text: String,
  pub links: Vec<String>,
  pub media: Option<String>,      // Media attachment URL if present
  pub feed_title: Option<String>, // Source feed title (for query feeds — display only)
  pub feed_url: Option<String>,   // Source feed URL (for query feeds — used for reliable lookup)
  pub read: bool,                 // Whether this entry has been read
  pub starred: bool,              // Whether this entry is a favourite
  pub scroll_position: usize,     // Last-read scroll offset (rows), for resuming
}

// ─── Fetching ─────────────────────────────────────────────────────────────────

/// Fetch multiple feeds concurrently with progress reporting
pub async fn fetch_feed_with_progress(
  feeds: Vec<FeedConfig>,
  tx: mpsc::UnboundedSender<FeedUpdate>,
) {
  // Build the client once; cloning it into each task is cheap (Arc internally).
  let client = build_client();
  let mut tasks = Vec::new();

  for feed_config in feeds {
    let tx_clone = tx.clone();
    let client = client.clone();
    let task = tokio::spawn(async move {
      // Avoid cloning `name` when it's `Some` — borrow as &str and convert
      // to owned only once, without a redundant intermediate clone.
      let feed_name = feed_config
        .name
        .as_deref()
        .unwrap_or(&feed_config.link)
        .to_owned();
      let _ = tx_clone.send(FeedUpdate::FetchingFeed(feed_name.clone()));

      match fetch_single_feed(&client, &feed_config.link).await {
        Ok(body) => match parse_single_feed(feed_config.clone(), &body) {
          Some(feed) => Some(feed),
          None => {
            let _ = tx_clone.send(FeedUpdate::FeedError {
              name: feed_name,
              error: "Failed to parse feed".to_string(),
            });
            None
          }
        },
        Err(err) => {
          let _ = tx_clone.send(FeedUpdate::FeedError {
            name: feed_name,
            error: format!("Failed to fetch: {}", err),
          });
          None
        }
      }
    });
    tasks.push(task);
  }

  let mut feed_list = Vec::new();
  for task in tasks {
    if let Ok(Some(feed)) = task.await {
      feed_list.push(feed);
    }
  }

  let _ = tx.send(FeedUpdate::Replace(feed_list));
  let _ = tx.send(FeedUpdate::FetchComplete);
}

/// Fetch a single feed from `url` using the provided client (which carries the
/// configured timeout).
async fn fetch_single_feed(client: &Client, url: &str) -> Result<String, ReqError> {
  client.get(url).send().await?.text().await
}

/// Fetch a subset of feeds concurrently, sending `UpdateSingle` for each result.
pub async fn fetch_feeds_subset_with_progress(
  feeds: Vec<FeedConfig>,
  tx: mpsc::UnboundedSender<FeedUpdate>,
) {
  // Build the client once; cloning it into each task is cheap (Arc internally).
  let client = build_client();
  let mut tasks = Vec::new();

  for feed_config in feeds {
    let tx_clone = tx.clone();
    let client = client.clone();
    let task = tokio::spawn(async move {
      // Avoid cloning `name` when it's `Some` — borrow as &str and convert
      // to owned only once, without a redundant intermediate clone.
      let feed_name = feed_config
        .name
        .as_deref()
        .unwrap_or(&feed_config.link)
        .to_owned();
      let _ = tx_clone.send(FeedUpdate::FetchingFeed(feed_name.clone()));

      match fetch_single_feed(&client, &feed_config.link).await {
        Ok(body) => match parse_single_feed(feed_config, &body) {
          Some(feed) => {
            let _ = tx_clone.send(FeedUpdate::UpdateSingle(feed));
          }
          None => {
            let _ = tx_clone.send(FeedUpdate::FeedError {
              name: feed_name,
              error: "Failed to parse feed".to_string(),
            });
          }
        },
        Err(err) => {
          let _ = tx_clone.send(FeedUpdate::FeedError {
            name: feed_name,
            error: format!("Failed to fetch: {}", err),
          });
        }
      }
    });
    tasks.push(task);
  }

  for task in tasks {
    let _ = task.await;
  }
  let _ = tx.send(FeedUpdate::FetchComplete);
}

// ─── Parsing ──────────────────────────────────────────────────────────────────
/// Parse a single feed from its body content
pub fn parse_single_feed(feed_config: FeedConfig, body: &str) -> Option<Feed> {
  let parsed = parser::parse(body.as_bytes()).ok()?;

  let rss_title = parsed.title.map(|t| t.content);
  let title = feed_config
    .name
    .or(rss_title)
    .unwrap_or_else(|| feed_config.link.clone());

  let entries = parsed
    .entries
    .into_iter()
    .map(|e| {
      let entry_title = e
        .title
        .map(|t| t.content)
        .unwrap_or_else(|| "Untitled".to_string());

      let published = e.published.or(e.updated).map(|dt| dt.to_rfc3339());

      let html_content = e
        .content
        .as_ref()
        .and_then(|c| c.body.clone())
        .or_else(|| {
          e.media
            .first()
            .and_then(|m| m.description.as_ref().map(|d| d.content.clone()))
        })
        .or_else(|| e.summary.as_ref().map(|s| s.content.clone()))
        .unwrap_or_default();

      let mut links: Vec<_> = e.links.into_iter().map(|l| l.href).collect();

      let text = if looks_like_html(&html_content) {
        // Resolve relative URLs against the entry's own link (falling back
        // to the feed URL), so feeds that emit relative paths still work.
        let base = links
          .first()
          .map(String::as_str)
          .unwrap_or(&feed_config.link);
        let converted = crate::content::html::html_to_markdown(&html_content, Some(base));
        for link in converted.links {
          if !links.contains(&link) {
            links.push(link);
          }
        }
        converted.markdown
      } else {
        html_content
      };

      let media = e
        .media
        .first()
        .and_then(|m| m.content.first())
        .and_then(|c| c.url.as_ref())
        .map(|u| u.to_string());

      FeedEntry {
        title: entry_title,
        published,
        text,
        links,
        media,
        feed_title: None,
        feed_url: None,
        read: false,
        starred: false,
        scroll_position: 0,
      }
    })
    .collect();

  Some(Feed {
    url: feed_config.link,
    archived: false,
    title,
    entries,
    tags: feed_config.tags,
  })
}

/// Check if content looks like HTML rather than plain text.
/// Returns true if the content contains HTML tags.
fn looks_like_html(s: &str) -> bool {
  s.contains('<') && s.contains('>')
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_parse_single_feed_atom() {
    let atom_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Test Blog</title>
  <entry>
    <title>First Post</title>
    <published>2024-01-15T10:00:00Z</published>
    <content type="html">&lt;p&gt;Hello world&lt;/p&gt;</content>
    <link href="https://example.com/first-post"/>
  </entry>
  <entry>
    <title>Second Post</title>
    <updated>2024-02-20T12:00:00Z</updated>
    <summary type="html">&lt;p&gt;Summary text&lt;/p&gt;</summary>
    <link href="https://example.com/second-post"/>
  </entry>
</feed>"#;

    let config = FeedConfig {
      link: "https://example.com/feed.xml".to_string(),
      name: None,
      tags: Some(vec!["blog".to_string()]),
      refresh: None,
    };

    let feed = parse_single_feed(config, atom_xml).unwrap();
    assert_eq!(feed.title, "Test Blog");
    assert_eq!(feed.url, "https://example.com/feed.xml");
    assert_eq!(feed.tags.as_ref().unwrap(), &vec!["blog".to_string()]);
    assert_eq!(feed.entries.len(), 2);
    assert_eq!(feed.entries[0].title, "First Post");
    assert!(feed.entries[0].published.is_some());
    assert!(!feed.entries[0].links.is_empty());
  }

  #[test]
  fn test_parse_single_feed_rss() {
    let rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>RSS Feed</title>
    <item>
      <title>RSS Post</title>
      <pubDate>Mon, 15 Jan 2024 10:00:00 +0000</pubDate>
      <description>&lt;p&gt;RSS content&lt;/p&gt;</description>
      <link>https://example.com/rss-post</link>
    </item>
  </channel>
</rss>"#;

    let config = FeedConfig {
      link: "https://example.com/rss".to_string(),
      name: None,
      tags: None,
      refresh: None,
    };

    let feed = parse_single_feed(config, rss_xml).unwrap();
    assert_eq!(feed.title, "RSS Feed");
    assert_eq!(feed.entries.len(), 1);
    assert_eq!(feed.entries[0].title, "RSS Post");
  }

  #[test]
  fn test_parse_single_feed_custom_name_overrides_title() {
    let atom_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Original Title</title>
</feed>"#;

    let config = FeedConfig {
      link: "https://example.com/feed.xml".to_string(),
      name: Some("My Custom Name".to_string()),
      tags: None,
      refresh: None,
    };

    let feed = parse_single_feed(config, atom_xml).unwrap();
    assert_eq!(feed.title, "My Custom Name");
  }

  #[test]
  fn test_parse_single_feed_falls_back_to_url_when_no_title() {
    // A minimal valid Atom feed without a <title>
    let atom_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <id>urn:uuid:fake</id>
</feed>"#;

    let config = FeedConfig {
      link: "https://example.com/notitle".to_string(),
      name: None,
      tags: None,
      refresh: None,
    };

    let feed = parse_single_feed(config, atom_xml).unwrap();
    assert_eq!(feed.title, "https://example.com/notitle");
  }

  #[test]
  fn test_parse_single_feed_invalid_xml() {
    let config = FeedConfig {
      link: "https://example.com/bad".to_string(),
      name: None,
      tags: None,
      refresh: None,
    };

    let result = parse_single_feed(config, "not xml at all");
    assert!(result.is_none());
  }

  #[test]
  fn test_parse_single_feed_entry_defaults() {
    let atom_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Feed</title>
  <entry>
    <id>urn:uuid:entry1</id>
  </entry>
</feed>"#;

    let config = FeedConfig {
      link: "https://example.com/feed.xml".to_string(),
      name: None,
      tags: None,
      refresh: None,
    };

    let feed = parse_single_feed(config, atom_xml).unwrap();
    assert_eq!(feed.entries.len(), 1);
    assert_eq!(feed.entries[0].title, "Untitled");
    assert!(feed.entries[0].published.is_none());
    assert!(!feed.entries[0].read);
    assert!(feed.entries[0].feed_title.is_none());
    assert!(feed.entries[0].media.is_none());
  }
  #[test]
  fn test_looks_like_html() {
    assert!(looks_like_html("<p>Hello</p>"));
    assert!(looks_like_html("Some <a href='test'>link</a>"));
    assert!(!looks_like_html("Just plain text"));
    assert!(!looks_like_html("Line one\nLine two\nLine three"));
    assert!(!looks_like_html("URL: https://example.com?foo=1&bar=2"));
  }

  #[test]
  fn test_youtube_media_description_preserves_newlines() {
    let youtube_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/" xmlns="http://www.w3.org/2005/Atom">
  <title>Test Channel</title>
  <entry>
    <id>yt:video:test123</id>
    <title>Test Video</title>
    <published>2026-03-31T20:00:27+00:00</published>
    <link rel="alternate" href="https://www.youtube.com/watch?v=test123"/>
    <media:group>
      <media:description>Check out the game on Steam: https://store.steampowered.com/app/1040200/
Support me on Patreon: https://www.patreon.com/LibrarianYT
Join the Discord: https://discord.gg/aWa84VVcTA</media:description>
    </media:group>
  </entry>
</feed>"#;

    let config = FeedConfig {
      link: "https://www.youtube.com/feeds/videos.xml".to_string(),
      name: None,
      tags: None,
      refresh: None,
    };

    let feed = parse_single_feed(config, youtube_xml).unwrap();
    let text = &feed.entries[0].text;

    // The description should preserve newlines between separate lines
    assert!(
      text.contains('\n'),
      "YouTube description should preserve newlines, got: {}",
      text
    );
    // Verify specific lines are separated
    assert!(text.contains("Steam: https://store.steampowered.com/app/1040200/\n"));
    assert!(text.contains("Patreon: https://www.patreon.com/LibrarianYT\n"));
  }
}
