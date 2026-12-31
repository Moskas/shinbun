use crate::feeds::{Feed, FeedEntry};
use chrono::{DateTime, Duration, Utc};

/// A parsed query: every term must match for an entry to be included.
///
/// Feed terms depend only on tags, so they can also be checked against
/// `feeds.toml` entries when deciding which feeds to refresh.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
  feed_terms: Vec<FeedTerm>,
  entry_terms: Vec<EntryTerm>,
}

#[derive(Debug, Clone, PartialEq)]
enum FeedTerm {
  /// `tags:a,b` — the feed has any of these tags.
  AnyTag(Vec<String>),
  /// `+tag` / `-tag`
  Tag { name: String, wanted: bool },
}

#[derive(Debug, Clone, PartialEq)]
enum EntryTerm {
  /// `+unread` / `-unread`
  Unread(bool),
  /// `+starred` / `-starred`
  Starred(bool),
  /// `@2-weeks-ago`
  NewerThan(DateTime<Utc>),
  /// `word` / `!word`, stored lowercased.
  Title { text: String, wanted: bool },
}

/// Parse a query string. Empty and `*` match everything.
pub fn parse_query(query: &str) -> Result<Query, String> {
  parse_query_at(query, Utc::now())
}

fn parse_query_at(query: &str, now: DateTime<Utc>) -> Result<Query, String> {
  let query = query.trim();
  let mut parsed = Query::default();

  // Checked before splitting on whitespace: `tags: blog , tech` is valid.
  if let Some(tags_part) = query.strip_prefix("tags:") {
    let tags = tags_part
      .split(',')
      .map(|s| s.trim().to_string())
      .filter(|s| !s.is_empty())
      .collect();
    parsed.feed_terms.push(FeedTerm::AnyTag(tags));
    return Ok(parsed);
  }

  for term in query.split_whitespace() {
    if term == "*" {
      continue;
    }
    if let Some(name) = term.strip_prefix('+') {
      parsed.push_tag(term, name, true)?;
    } else if let Some(name) = term.strip_prefix('-') {
      parsed.push_tag(term, name, false)?;
    } else if let Some(age) = term.strip_prefix('@') {
      let cutoff = parse_age(age)
        .and_then(|age| now.checked_sub_signed(age))
        .ok_or_else(|| format!("invalid age '{term}' (use e.g. @2-weeks-ago or @2w)"))?;
      parsed.entry_terms.push(EntryTerm::NewerThan(cutoff));
    } else {
      let (text, wanted) = match term.strip_prefix('!') {
        Some(text) => (text, false),
        None => (term, true),
      };
      if text.is_empty() {
        return Err(format!("'{term}' needs a word after it"));
      }
      parsed.entry_terms.push(EntryTerm::Title {
        text: text.to_lowercase(),
        wanted,
      });
    }
  }

  Ok(parsed)
}

/// Parse `2-weeks-ago`, `2-weeks` or `2w`. Months are 30 days, years 365.
fn parse_age(age: &str) -> Option<Duration> {
  let split_at = age.find(|c: char| !c.is_ascii_digit())?;
  let (count, unit) = age.split_at(split_at);
  let count: i64 = count.parse().ok()?;
  let unit = unit.strip_suffix("-ago").unwrap_or(unit);
  let hours = match unit.strip_prefix('-').unwrap_or(unit) {
    "h" | "hour" | "hours" => 1,
    "d" | "day" | "days" => 24,
    "w" | "week" | "weeks" => 7 * 24,
    "m" | "month" | "months" => 30 * 24,
    "y" | "year" | "years" => 365 * 24,
    _ => return None,
  };
  Duration::try_hours(count.checked_mul(hours)?)
}

impl Query {
  fn push_tag(&mut self, term: &str, name: &str, wanted: bool) -> Result<(), String> {
    match name.to_lowercase().as_str() {
      "" => return Err(format!("'{term}' needs a tag after it")),
      "unread" => self.entry_terms.push(EntryTerm::Unread(wanted)),
      "starred" => self.entry_terms.push(EntryTerm::Starred(wanted)),
      _ => self.feed_terms.push(FeedTerm::Tag {
        name: name.to_string(),
        wanted,
      }),
    }
    Ok(())
  }

  fn matches_tags(&self, tags: Option<&[String]>) -> bool {
    let has = |name: &str| {
      tags
        .unwrap_or_default()
        .iter()
        .any(|tag| tag.eq_ignore_ascii_case(name))
    };
    self.feed_terms.iter().all(|term| match term {
      FeedTerm::AnyTag(names) => names.iter().any(|name| has(name)),
      FeedTerm::Tag { name, wanted } => has(name) == *wanted,
    })
  }

  /// Archived feeds only hold favourites, so they are left out of queries
  /// that do not ask for favourites.
  fn matches_feed(&self, feed: &Feed) -> bool {
    (!feed.archived || self.entry_terms.contains(&EntryTerm::Starred(true)))
      && self.matches_tags(feed.tags.as_deref())
  }

  fn matches_entry(&self, entry: &FeedEntry) -> bool {
    self.entry_terms.iter().all(|term| match term {
      EntryTerm::Unread(wanted) => entry.read != *wanted,
      EntryTerm::Starred(wanted) => entry.starred == *wanted,
      EntryTerm::NewerThan(cutoff) => entry
        .published
        .as_deref()
        .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
        .is_some_and(|date| date >= *cutoff),
      EntryTerm::Title { text, wanted } => entry.title.to_lowercase().contains(text) == *wanted,
    })
  }

  fn matching<'a>(&'a self, feeds: &'a [Feed]) -> impl Iterator<Item = (&'a Feed, &'a FeedEntry)> {
    feeds
      .iter()
      .filter(|feed| self.matches_feed(feed))
      .flat_map(|feed| feed.entries.iter().map(move |entry| (feed, entry)))
      .filter(|(_, entry)| self.matches_entry(entry))
  }

  /// Whether read entries show up even while they are hidden elsewhere: the
  /// query asks for read entries or favourites. `+unread` never does.
  pub fn overrides_hide_read(&self) -> bool {
    let has = |term| self.entry_terms.contains(&term);
    !has(EntryTerm::Unread(true))
      && (has(EntryTerm::Unread(false)) || has(EntryTerm::Starred(true)))
  }

  /// Number of matching entries, without cloning any of them.
  pub fn count(&self, feeds: &[Feed]) -> usize {
    self.matching(feeds).count()
  }
}

/// Rewrite `tags:x` as the equivalent `+x`, if there is one.
pub fn single_tag_term(query: &str) -> Option<String> {
  let tag = query.strip_prefix("tags:")?.trim();
  let is_plain = !tag.is_empty()
    && !tag.contains(|c: char| c == ',' || c.is_whitespace())
    && !["unread", "starred"].contains(&tag.to_lowercase().as_str());
  is_plain.then(|| format!("+{tag}"))
}

/// Clone `entry` with its source feed recorded, as query feeds need.
pub fn entry_with_source(feed: &Feed, entry: &FeedEntry) -> FeedEntry {
  FeedEntry {
    feed_title: Some(feed.title.clone()),
    feed_url: Some(feed.url.clone()),
    ..entry.clone()
  }
}

/// Apply a query to a list of feeds and return the aggregated entries.
pub fn apply_query(feeds: &[Feed], query: &str) -> Result<Vec<FeedEntry>, String> {
  let query = parse_query(query)?;
  let mut entries: Vec<FeedEntry> = query
    .matching(feeds)
    .map(|(feed, entry)| entry_with_source(feed, entry))
    .collect();
  sort_entries_by_published_desc(&mut entries);
  Ok(entries)
}

/// Sort entries by `published` descending, placing entries without a date last.
pub fn sort_entries_by_published_desc(entries: &mut [FeedEntry]) {
  // `None < Some(_)`, so the reversed comparison puts undated entries last.
  entries.sort_by(|a, b| b.published.cmp(&a.published));
}

/// Check if a feed from `feeds.toml` matches the tag part of a query.
/// Used by the targeted refresh to find which feeds to re-fetch.
pub fn config_feed_matches(fc: &crate::config::Feed, query: &Query) -> bool {
  query.matches_tags(fc.tags.as_deref())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn entry(title: &str, published: Option<&str>) -> FeedEntry {
    FeedEntry {
      title: title.to_string(),
      published: published.map(str::to_string),
      ..Default::default()
    }
  }

  fn feed(title: &str, tags: Option<&[&str]>, entries: Vec<FeedEntry>) -> Feed {
    Feed {
      url: format!("https://{title}"),
      title: title.to_string(),
      entries,
      tags: tags.map(|tags| tags.iter().map(|t| t.to_string()).collect()),
      archived: false,
    }
  }

  fn config_feed(tags: Option<&[&str]>) -> crate::config::Feed {
    crate::config::Feed {
      link: "https://example.com".to_string(),
      tags: tags.map(|tags| tags.iter().map(|t| t.to_string()).collect()),
      ..Default::default()
    }
  }

  fn titles(feeds: &[Feed], query: &str) -> Vec<String> {
    apply_query(feeds, query)
      .unwrap()
      .into_iter()
      .map(|e| e.title)
      .collect()
  }

  /// One entry per feed, titled after the feed.
  fn tagged_feeds() -> Vec<Feed> {
    vec![
      feed("rust", Some(&["Blog", "rust"]), vec![entry("rust", None)]),
      feed("lisp", Some(&["blog", "emacs"]), vec![entry("lisp", None)]),
      feed("news", Some(&["news"]), vec![entry("news", None)]),
      feed("untagged", None, vec![entry("untagged", None)]),
    ]
  }

  #[test]
  fn test_match_everything() {
    let feeds = tagged_feeds();
    for query in ["", "   ", "*", "  *  "] {
      assert_eq!(titles(&feeds, query).len(), 4, "query {query:?}");
    }
  }

  #[test]
  fn test_legacy_tags_match_any() {
    let feeds = tagged_feeds();
    for query in ["tags:rust,news", "tags: RUST , news ", "tags:,,rust,news,,"] {
      assert_eq!(titles(&feeds, query), ["rust", "news"], "query {query:?}");
    }
    assert!(titles(&feeds, "tags:").is_empty());
    assert!(titles(&feeds, "tags:nonexistent").is_empty());
  }

  #[test]
  fn test_include_and_exclude_tags() {
    let feeds = tagged_feeds();
    assert_eq!(titles(&feeds, "+blog"), ["rust", "lisp"]);
    assert_eq!(titles(&feeds, "+blog -emacs"), ["rust"]);
    assert_eq!(titles(&feeds, "+BLOG +Emacs"), ["lisp"]);
    // Untagged feeds lack every tag, so an exclusion keeps them.
    assert_eq!(titles(&feeds, "-blog"), ["news", "untagged"]);
  }

  #[test]
  fn test_entry_state_terms() {
    let mut read = entry("read", None);
    read.read = true;
    let mut starred = entry("starred", None);
    starred.starred = true;
    // A real tag with a virtual tag's name must not shadow the state.
    let feeds = vec![feed("f", Some(&["unread"]), vec![read, starred])];
    assert_eq!(titles(&feeds, "+unread"), ["starred"]);
    assert_eq!(titles(&feeds, "-unread"), ["read"]);
    assert_eq!(titles(&feeds, "+starred"), ["starred"]);
    assert_eq!(titles(&feeds, "-starred"), ["read"]);
  }

  #[test]
  fn test_title_terms() {
    let feeds = vec![feed(
      "f",
      None,
      vec![
        entry("Rust 2.0 released", None),
        entry("Sponsored: Rust course", None),
        entry("Other", None),
      ],
    )];
    assert_eq!(titles(&feeds, "rust !SPONSORED"), ["Rust 2.0 released"]);
  }

  #[test]
  fn test_age_terms() {
    let now = DateTime::parse_from_rfc3339("2024-03-15T00:00:00Z")
      .unwrap()
      .to_utc();
    let recent = entry("recent", Some("2024-03-10T00:00:00+00:00"));
    let old = entry("old", Some("2024-01-01T00:00:00+00:00"));
    let undated = entry("undated", None);
    for query in ["@2-weeks-ago", "@2-weeks", "@2w", "@14d", "@336h", "@1m"] {
      let query = parse_query_at(query, now).unwrap();
      assert!(query.matches_entry(&recent), "{query:?}");
      assert!(!query.matches_entry(&old), "{query:?}");
      assert!(!query.matches_entry(&undated), "{query:?}");
    }
    assert!(parse_query_at("@1-year-ago", now)
      .unwrap()
      .matches_entry(&old));
  }

  #[test]
  fn test_malformed_terms_are_errors() {
    for query in [
      "+",
      "-",
      "!",
      "@",
      "@2",
      "@weeks",
      "@2-fortnights-ago",
      "@99999999999999999999w",
      "@9999999999999999y",
      "@999999999y",
    ] {
      assert!(parse_query(query).is_err(), "query {query:?}");
    }
  }

  #[test]
  fn test_archived_feeds_need_starred_term() {
    let mut favourite = entry("fav", None);
    favourite.starred = true;
    let mut archived = feed("gone", Some(&["blog"]), vec![favourite]);
    archived.archived = true;
    let feeds = vec![archived];
    assert!(titles(&feeds, "*").is_empty());
    assert!(titles(&feeds, "+blog").is_empty());
    assert_eq!(titles(&feeds, "+starred"), ["fav"]);
    assert_eq!(titles(&feeds, "+starred +blog"), ["fav"]);
  }

  #[test]
  fn test_apply_query_sorts_newest_first_and_undated_last() {
    let feeds = vec![
      feed(
        "a",
        None,
        vec![
          entry("undated", None),
          entry("jan", Some("2024-01-01T00:00:00Z")),
          entry("mar", Some("2024-03-01T00:00:00Z")),
        ],
      ),
      feed("b", None, vec![entry("feb", Some("2024-02-01T00:00:00Z"))]),
    ];
    let entries = apply_query(&feeds, "*").unwrap();
    let order: Vec<&str> = entries.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(order, ["mar", "feb", "jan", "undated"]);
    assert_eq!(entries[1].feed_title.as_deref(), Some("b"));
    assert_eq!(entries[1].feed_url.as_deref(), Some("https://b"));
  }

  #[test]
  fn test_single_tag_term() {
    assert_eq!(single_tag_term("tags:Blog").as_deref(), Some("+Blog"));
    for query in ["tags:", "tags:a,b", "tags:a b", "tags:Unread", "+blog", ""] {
      assert_eq!(single_tag_term(query), None, "query {query:?}");
    }
  }

  #[test]
  fn test_count_matches_apply() {
    let feeds = tagged_feeds();
    assert_eq!(parse_query("+blog").unwrap().count(&feeds), 2);
  }

  #[test]
  fn test_config_feed_matches_ignores_entry_terms() {
    let query = parse_query("+rust -python +unread @1d word").unwrap();
    assert!(config_feed_matches(&config_feed(Some(&["rust"])), &query));
    assert!(!config_feed_matches(
      &config_feed(Some(&["rust", "python"])),
      &query
    ));
    assert!(!config_feed_matches(&config_feed(None), &query));
    assert!(config_feed_matches(
      &config_feed(None),
      &parse_query("*").unwrap()
    ));
  }
}
