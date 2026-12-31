use crate::feeds::{EntryKey, Feed, FeedEntry};
use rusqlite::{params, Connection, OptionalExtension, Result, Row};
use std::collections::HashSet;
use std::path::PathBuf;

pub struct CacheStats {
  pub feed_count: usize,
  pub entry_count: usize,
  pub read_count: usize,
  pub unread_count: usize,
}

/// Boolean per-entry columns that can be changed in bulk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryFlag {
  Read,
  Starred,
  /// Soft delete: the row stays, so re-fetching the feed (which upserts on the
  /// same key) never resurrects the entry.
  Deleted,
}

pub struct FeedCache {
  conn: Connection,
}

impl FeedCache {
  /// Create a new cache instance and initialize the database
  pub fn new(db_path: PathBuf) -> Result<Self> {
    let conn = Connection::open(db_path)?;
    // Enable foreign key enforcement for ON DELETE CASCADE to work.
    conn.execute("PRAGMA foreign_keys = ON", [])?;
    Self::init_schema(&conn)?;
    Ok(Self { conn })
  }

  /// Initialize the database schema
  fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute(
      "CREATE TABLE IF NOT EXISTS feeds (
        id INTEGER PRIMARY KEY,
        url TEXT NOT NULL UNIQUE,
        title TEXT NOT NULL,
        last_fetched INTEGER NOT NULL,
        tags TEXT,
        position INTEGER NOT NULL DEFAULT 0,
        refresh_interval_secs INTEGER,
        archived INTEGER NOT NULL DEFAULT 0
      )",
      [],
    )?;

    conn.execute(
      "CREATE TABLE IF NOT EXISTS entries (
        id INTEGER PRIMARY KEY,
        feed_id INTEGER NOT NULL,
        title TEXT NOT NULL,
        published TEXT,
        text TEXT NOT NULL,
        links TEXT NOT NULL,
        media TEXT NOT NULL,
        read INTEGER NOT NULL DEFAULT 0,
        scroll_position INTEGER NOT NULL DEFAULT 0,
        deleted INTEGER NOT NULL DEFAULT 0,
        starred INTEGER NOT NULL DEFAULT 0,
        FOREIGN KEY(feed_id) REFERENCES feeds(id) ON DELETE CASCADE
      )",
      [],
    )?;

    // Migrate existing databases that may lack the read column
    let has_read_col: bool = conn
      .query_row(
        "SELECT COUNT(*) FROM pragma_table_info('entries') WHERE name = 'read'",
        [],
        |row| row.get::<_, i64>(0),
      )
      .unwrap_or(0)
      > 0;

    if !has_read_col {
      conn.execute(
        "ALTER TABLE entries ADD COLUMN read INTEGER NOT NULL DEFAULT 0",
        [],
      )?;
    }

    // Migrate existing databases that may lack the scroll_position column
    let has_scroll_col: bool = conn
      .query_row(
        "SELECT COUNT(*) FROM pragma_table_info('entries') WHERE name = 'scroll_position'",
        [],
        |row| row.get::<_, i64>(0),
      )
      .unwrap_or(0)
      > 0;

    if !has_scroll_col {
      conn.execute(
        "ALTER TABLE entries ADD COLUMN scroll_position INTEGER NOT NULL DEFAULT 0",
        [],
      )?;
    }

    // Migrate existing databases that may lack the deleted column
    let has_deleted_col: bool = conn
      .query_row(
        "SELECT COUNT(*) FROM pragma_table_info('entries') WHERE name = 'deleted'",
        [],
        |row| row.get::<_, i64>(0),
      )
      .unwrap_or(0)
      > 0;

    if !has_deleted_col {
      conn.execute(
        "ALTER TABLE entries ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0",
        [],
      )?;
    }

    // Migrate existing databases that may lack the refresh_interval_secs column
    let has_refresh_col: bool = conn
      .query_row(
        "SELECT COUNT(*) FROM pragma_table_info('feeds') WHERE name = 'refresh_interval_secs'",
        [],
        |row| row.get::<_, i64>(0),
      )
      .unwrap_or(0)
      > 0;

    if !has_refresh_col {
      conn.execute(
        "ALTER TABLE feeds ADD COLUMN refresh_interval_secs INTEGER",
        [],
      )?;
    }

    // Migrate existing databases that may lack the starred column
    let has_starred_col: bool = conn
      .query_row(
        "SELECT COUNT(*) FROM pragma_table_info('entries') WHERE name = 'starred'",
        [],
        |row| row.get::<_, i64>(0),
      )
      .unwrap_or(0)
      > 0;

    if !has_starred_col {
      conn.execute(
        "ALTER TABLE entries ADD COLUMN starred INTEGER NOT NULL DEFAULT 0",
        [],
      )?;
    }

    // Migrate existing databases that may lack the archived column
    let has_archived_col: bool = conn
      .query_row(
        "SELECT COUNT(*) FROM pragma_table_info('feeds') WHERE name = 'archived'",
        [],
        |row| row.get::<_, i64>(0),
      )
      .unwrap_or(0)
      > 0;

    if !has_archived_col {
      conn.execute(
        "ALTER TABLE feeds ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
        [],
      )?;
    }

    conn.execute("CREATE INDEX IF NOT EXISTS idx_feed_url ON feeds(url)", [])?;

    // Unique index that drives incremental upserts in save_feed.
    // COALESCE maps NULL published dates to '' so the uniqueness check
    // works correctly even when published is absent.
    conn.execute(
      "CREATE UNIQUE INDEX IF NOT EXISTS idx_entry_unique
       ON entries(feed_id, title, COALESCE(published, ''))",
      [],
    )?;

    Ok(())
  }

  /// Save or update a feed and its entries incrementally.
  ///
  /// - The feed row itself is updated in-place (keeping its primary key so
  ///   the ON DELETE CASCADE on entries is never accidentally triggered).
  /// - Entries that already exist in the DB have their content refreshed but
  ///   their `read` flag is left untouched.
  /// - Entries that have aged out of the remote feed are kept in the DB so
  ///   the user never loses history or read state.
  /// - All entry upserts are wrapped in a single transaction so the operation
  ///   is both atomic and fast (one fsync instead of one per entry).
  /// - `refresh_interval_secs`: when `Some`, stored so startup can decide
  ///   whether the feed is due for re-fetching.
  pub fn save_feed(
    &self,
    feed: &Feed,
    position: usize,
    refresh_interval_secs: Option<u64>,
  ) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let tags_json = feed
      .tags
      .as_ref()
      .map(|t| serde_json::to_string(t).unwrap_or_default());
    let interval = refresh_interval_secs.map(|s| s as i64);

    // Upsert the feed row and retrieve its id in a single round-trip using
    // RETURNING (available since SQLite 3.35.0, released March 2021).
    let feed_id: i64 = self.conn.query_row(
      "INSERT INTO feeds (url, title, last_fetched, tags, position, refresh_interval_secs)
       VALUES (?1, ?2, ?3, ?4, ?5, ?6)
       ON CONFLICT(url) DO UPDATE SET
         title                 = excluded.title,
         last_fetched          = excluded.last_fetched,
         tags                  = excluded.tags,
         position              = excluded.position,
         refresh_interval_secs = excluded.refresh_interval_secs,
         archived              = 0
       RETURNING id",
      params![
        feed.url,
        feed.title,
        now,
        tags_json,
        position as i64,
        interval
      ],
      |row| row.get(0),
    )?;

    // Wrap all entry upserts in one explicit transaction.
    // Without this each execute() starts and commits its own implicit
    // transaction, which requires a full fsync per entry — very slow for
    // feeds with many items (e.g. planet.emacslife.com).
    let tx = self.conn.unchecked_transaction()?;

    let mut stmt = tx.prepare_cached(
      "INSERT INTO entries (feed_id, title, published, text, links, media, read, scroll_position)
       VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0)
       ON CONFLICT(feed_id, title, COALESCE(published, '')) DO UPDATE SET
         text  = excluded.text,
         links = excluded.links,
         media = excluded.media
         -- `read`, `starred` and `scroll_position` are intentionally omitted: never reset on re-fetch",
    )?;

    for entry in &feed.entries {
      let links_json = serde_json::to_string(&entry.links).unwrap_or_default();
      let media_str = entry.media.as_deref().unwrap_or("");
      stmt.execute(params![
        feed_id,
        entry.title,
        entry.published,
        entry.text,
        links_json,
        media_str,
      ])?;
    }

    drop(stmt); // release borrow on tx before commit
    tx.commit()
  }

  pub fn mark_entry_read(
    &self,
    feed_url: &str,
    entry_title: &str,
    published: Option<&str>,
  ) -> Result<()> {
    self.conn.execute(
      "UPDATE entries SET read = 1
       WHERE feed_id = (SELECT id FROM feeds WHERE url = ?1)
         AND title = ?2
         AND published IS ?3",
      params![feed_url, entry_title, published],
    )?;
    Ok(())
  }

  /// Set one flag on many entries in a single transaction, so either all of
  /// them change or none do.
  pub fn set_entries_flag(&self, keys: &[EntryKey], flag: EntryFlag, value: bool) -> Result<()> {
    let column = match flag {
      EntryFlag::Read => "read",
      EntryFlag::Starred => "starred",
      EntryFlag::Deleted => "deleted",
    };
    let tx = self.conn.unchecked_transaction()?;
    {
      let mut stmt = tx.prepare(&format!(
        "UPDATE entries SET {column} = ?4
         WHERE feed_id = (SELECT id FROM feeds WHERE url = ?1)
           AND title = ?2
           AND published IS ?3"
      ))?;
      for key in keys {
        stmt.execute(params![key.feed_url, key.title, key.published, value])?;
      }
    }
    tx.commit()
  }

  /// Mark every entry of a feed as read in a single statement.
  pub fn mark_feed_read(&self, feed_url: &str) -> Result<()> {
    self.conn.execute(
      "UPDATE entries SET read = 1
       WHERE feed_id = (SELECT id FROM feeds WHERE url = ?1)",
      params![feed_url],
    )?;
    Ok(())
  }

  /// Persist the scroll position (in rows) for a specific entry.
  pub fn set_entry_scroll_position(
    &self,
    feed_url: &str,
    entry_title: &str,
    published: Option<&str>,
    position: usize,
  ) -> Result<()> {
    self.conn.execute(
      "UPDATE entries SET scroll_position = ?4
       WHERE feed_id = (SELECT id FROM feeds WHERE url = ?1)
         AND title = ?2
         AND (published = ?3 OR (published IS NULL AND ?3 IS NULL))",
      params![feed_url, entry_title, published, position as i64],
    )?;
    Ok(())
  }

  /// Load all cached feeds ordered by position.
  ///
  /// The entry statement is prepared once outside the per-feed loop so the
  /// query is compiled only a single time regardless of how many feeds exist.
  pub fn load_all_feeds(&self) -> Result<Vec<Feed>> {
    let mut feed_stmt = self
      .conn
      .prepare("SELECT id, url, title, tags, archived FROM feeds ORDER BY position")?;

    // Prepare the entry query once — reused for every feed in the loop below.
    let mut entry_stmt = self.conn.prepare(
      "SELECT title, published, text, links, media, read, scroll_position, starred
       FROM entries
       WHERE feed_id = ?1 AND deleted = 0
       ORDER BY published DESC",
    )?;

    let feed_data = feed_stmt
      .query_map([], |row| {
        Ok((
          row.get::<_, i64>(0)?,
          row.get::<_, String>(1)?,
          row.get::<_, String>(2)?,
          row.get::<_, Option<String>>(3)?,
          row.get::<_, bool>(4)?,
        ))
      })?
      .collect::<Result<Vec<_>>>()?;

    let mut feeds = Vec::with_capacity(feed_data.len());

    for (feed_id, url, title, tags_json, archived) in feed_data {
      let tags = tags_json.and_then(|json| serde_json::from_str(&json).ok());

      let entries = entry_stmt
        .query_map(params![feed_id], entry_from_row)?
        .collect::<Result<Vec<_>>>()?;

      feeds.push(Feed {
        url,
        title,
        entries,
        tags,
        archived,
      });
    }

    Ok(feeds)
  }

  /// Load a single feed by its URL.
  pub fn load_feed_by_url(&self, url: &str) -> Result<Option<Feed>> {
    let feed_row = self
      .conn
      .query_row(
        "SELECT id, url, title, tags, archived FROM feeds WHERE url = ?1",
        params![url],
        |row| {
          Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, bool>(4)?,
          ))
        },
      )
      .optional()?;

    let Some((feed_id, url, title, tags_json, archived)) = feed_row else {
      return Ok(None);
    };

    let tags = tags_json.and_then(|json| serde_json::from_str(&json).ok());

    let mut entry_stmt = self.conn.prepare(
      "SELECT title, published, text, links, media, read, scroll_position, starred
       FROM entries
       WHERE feed_id = ?1 AND deleted = 0
       ORDER BY published DESC",
    )?;

    let entries = entry_stmt
      .query_map(params![feed_id], entry_from_row)?
      .collect::<Result<Vec<_>>>()?;

    Ok(Some(Feed {
      url,
      title,
      entries,
      tags,
      archived,
    }))
  }

  /// Return the unix timestamp of the last successful fetch for `url`,
  /// or `None` if the feed is not in the cache.
  pub fn get_last_fetched(&self, url: &str) -> Result<Option<i64>> {
    self
      .conn
      .query_row(
        "SELECT last_fetched FROM feeds WHERE url = ?1",
        params![url],
        |row| row.get(0),
      )
      .optional()
  }

  /// Check if a feed exists in cache. Archived feeds do not count, so a feed
  /// that is added back to `feeds.toml` gets fetched again.
  pub fn has_feed(&self, url: &str) -> Result<bool> {
    let count: i64 = self.conn.query_row(
      "SELECT COUNT(*) FROM feeds WHERE url = ?1 AND archived = 0",
      params![url],
      |row| row.get(0),
    )?;
    Ok(count > 0)
  }

  /// Remove every feed from the cache whose URL is **not** present in
  /// `active_urls` (i.e. feeds that have been deleted from `feeds.toml`).
  ///
  /// Favourites are kept: a removed feed that still has some is archived with
  /// only those entries, instead of being deleted.
  ///
  /// Returns the number of feeds that were deleted or newly archived.
  pub fn remove_dead_feeds(&self, active_urls: &[&str]) -> Result<usize> {
    // rusqlite doesn't support variable-length IN lists natively, so the
    // placeholders are generated. An empty list matches every feed.
    let placeholders = (1..=active_urls.len())
      .map(|i| format!("?{i}"))
      .collect::<Vec<_>>()
      .join(", ");
    let dead = format!("url NOT IN ({placeholders})");
    let args = || rusqlite::params_from_iter(active_urls);

    let tx = self.conn.unchecked_transaction()?;
    tx.execute(
      &format!(
        "DELETE FROM entries
         WHERE feed_id IN (SELECT id FROM feeds WHERE {dead})
           AND NOT (starred = 1 AND deleted = 0)"
      ),
      args(),
    )?;
    let deleted = tx.execute(
      &format!(
        "DELETE FROM feeds
         WHERE {dead} AND NOT EXISTS (SELECT 1 FROM entries WHERE feed_id = feeds.id)"
      ),
      args(),
    )?;
    let archived = tx.execute(
      &format!("UPDATE feeds SET archived = 1 WHERE {dead} AND archived = 0"),
      args(),
    )?;
    tx.commit()?;
    Ok(deleted + archived)
  }

  /// Return `(url, title)` for every feed in the cache that is **not** present
  /// in `active_urls` and not already archived. Does not modify the database.
  pub fn list_dead_feeds(&self, active_urls: &[&str]) -> Result<Vec<(String, String)>> {
    let mut stmt = self
      .conn
      .prepare("SELECT url, title FROM feeds WHERE archived = 0")?;
    let active: HashSet<&str> = active_urls.iter().copied().collect();
    let dead = stmt
      .query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
      })?
      .filter_map(|r| r.ok())
      .filter(|(url, _)| !active.contains(url.as_str()))
      .collect();
    Ok(dead)
  }

  /// Aggregate statistics about the current cache contents.
  pub fn get_stats(&self) -> Result<CacheStats> {
    let feed_count: i64 =
      self
        .conn
        .query_row("SELECT COUNT(*) FROM feeds WHERE archived = 0", [], |r| {
          r.get(0)
        })?;
    let entry_count: i64 =
      self
        .conn
        .query_row("SELECT COUNT(*) FROM entries WHERE deleted = 0", [], |r| {
          r.get(0)
        })?;
    let read_count: i64 = self.conn.query_row(
      "SELECT COUNT(*) FROM entries WHERE deleted = 0 AND read = 1",
      [],
      |r| r.get(0),
    )?;
    Ok(CacheStats {
      feed_count: feed_count as usize,
      entry_count: entry_count as usize,
      read_count: read_count as usize,
      unread_count: (entry_count - read_count) as usize,
    })
  }

  /// Create a cache backed by an in-memory SQLite database (for testing).
  #[cfg(test)]
  pub fn new_in_memory() -> Result<Self> {
    let conn = Connection::open_in_memory()?;
    conn.execute("PRAGMA foreign_keys = ON", [])?;
    Self::init_schema(&conn)?;
    Ok(Self { conn })
  }
}

/// Build an entry from a row selected as `title, published, text, links, media,
/// read, scroll_position, starred`.
fn entry_from_row(row: &Row) -> Result<FeedEntry> {
  let links_json: String = row.get(3)?;
  let media: String = row.get(4)?;
  let scroll_position: i64 = row.get(6)?;
  Ok(FeedEntry {
    title: row.get(0)?,
    published: row.get(1)?,
    text: row.get(2)?,
    links: serde_json::from_str(&links_json).unwrap_or_default(),
    media: (!media.is_empty()).then_some(media),
    feed_title: None,
    feed_url: None,
    read: row.get(5)?,
    scroll_position: scroll_position.max(0) as usize,
    starred: row.get(7)?,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn make_feed(url: &str, title: &str, entries: Vec<FeedEntry>) -> Feed {
    Feed {
      url: url.to_string(),
      archived: false,
      title: title.to_string(),
      entries,
      tags: None,
    }
  }

  fn make_entry(title: &str, published: Option<&str>) -> FeedEntry {
    FeedEntry {
      title: title.to_string(),
      published: published.map(|s| s.to_string()),
      text: format!("Content of {}", title),
      links: vec![format!("https://example.com/{}", title)],
      media: None,
      feed_title: None,
      feed_url: None,
      read: false,
      scroll_position: 0,
      starred: false,
    }
  }

  fn key(title: &str, published: Option<&str>) -> EntryKey {
    EntryKey::new("https://example.com/rss", &make_entry(title, published))
  }

  #[test]
  fn test_create_in_memory_cache() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feeds = cache.load_all_feeds().unwrap();
    assert!(feeds.is_empty());
  }

  #[test]
  fn test_save_and_load_feed() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Example Feed",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z")),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z")),
      ],
    );

    cache.save_feed(&feed, 0, None).unwrap();
    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds.len(), 1);
    assert_eq!(feeds[0].title, "Example Feed");
    assert_eq!(feeds[0].url, "https://example.com/rss");
    assert_eq!(feeds[0].entries.len(), 2);
    // Entries should be ordered by published DESC
    assert_eq!(feeds[0].entries[0].title, "Post 2");
    assert_eq!(feeds[0].entries[1].title, "Post 1");
  }

  #[test]
  fn test_deleted_entry_is_not_resurrected_by_refetch() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Example Feed",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z")),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z")),
      ],
    );

    cache.save_feed(&feed, 0, None).unwrap();
    cache
      .set_entries_flag(
        &[key("Post 1", Some("2024-01-01T00:00:00Z"))],
        EntryFlag::Deleted,
        true,
      )
      .unwrap();

    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].entries.len(), 1);
    assert_eq!(feeds[0].entries[0].title, "Post 2");

    // Re-fetching the feed (same upsert path main.rs uses on refresh) must
    // not bring the deleted entry back, even though it's still present in
    // the "remote" feed data being saved.
    cache.save_feed(&feed, 0, None).unwrap();

    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].entries.len(), 1);
    assert_eq!(feeds[0].entries[0].title, "Post 2");
  }

  #[test]
  fn test_save_feed_with_tags() {
    let cache = FeedCache::new_in_memory().unwrap();
    let mut feed = make_feed("https://example.com/rss", "Tagged Feed", vec![]);
    feed.tags = Some(vec!["blog".to_string(), "tech".to_string()]);

    cache.save_feed(&feed, 0, None).unwrap();
    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].tags.as_ref().unwrap().len(), 2);
    assert!(feeds[0]
      .tags
      .as_ref()
      .unwrap()
      .contains(&"blog".to_string()));
    assert!(feeds[0]
      .tags
      .as_ref()
      .unwrap()
      .contains(&"tech".to_string()));
  }

  #[test]
  fn test_save_feed_upsert_updates_title() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed1 = make_feed("https://example.com/rss", "Old Title", vec![]);
    cache.save_feed(&feed1, 0, None).unwrap();

    let feed2 = make_feed("https://example.com/rss", "New Title", vec![]);
    cache.save_feed(&feed2, 0, None).unwrap();

    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds.len(), 1);
    assert_eq!(feeds[0].title, "New Title");
  }

  #[test]
  fn test_entry_upsert_preserves_read_state() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![make_entry("Post 1", Some("2024-01-01T00:00:00Z"))],
    );
    cache.save_feed(&feed, 0, None).unwrap();

    // Mark the entry as read
    cache
      .mark_entry_read(
        "https://example.com/rss",
        "Post 1",
        Some("2024-01-01T00:00:00Z"),
      )
      .unwrap();

    // Re-save the feed (simulating a refresh)
    cache.save_feed(&feed, 0, None).unwrap();

    // Entry should still be read
    let feeds = cache.load_all_feeds().unwrap();
    assert!(feeds[0].entries[0].read);
  }

  #[test]
  fn test_mark_entry_read_and_unread() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![make_entry("Post 1", Some("2024-01-01T00:00:00Z"))],
    );
    cache.save_feed(&feed, 0, None).unwrap();

    // Initially unread
    let feeds = cache.load_all_feeds().unwrap();
    assert!(!feeds[0].entries[0].read);

    // Mark read
    cache
      .mark_entry_read(
        "https://example.com/rss",
        "Post 1",
        Some("2024-01-01T00:00:00Z"),
      )
      .unwrap();
    let feeds = cache.load_all_feeds().unwrap();
    assert!(feeds[0].entries[0].read);

    // Mark unread
    cache
      .set_entries_flag(
        &[key("Post 1", Some("2024-01-01T00:00:00Z"))],
        EntryFlag::Read,
        false,
      )
      .unwrap();
    let feeds = cache.load_all_feeds().unwrap();
    assert!(!feeds[0].entries[0].read);
  }

  #[test]
  fn test_set_entry_scroll_position_roundtrip() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![make_entry("Post 1", Some("2024-01-01T00:00:00Z"))],
    );
    cache.save_feed(&feed, 0, None).unwrap();

    // Defaults to 0
    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].entries[0].scroll_position, 0);

    cache
      .set_entry_scroll_position(
        "https://example.com/rss",
        "Post 1",
        Some("2024-01-01T00:00:00Z"),
        42,
      )
      .unwrap();
    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].entries[0].scroll_position, 42);
  }

  #[test]
  fn test_entry_upsert_preserves_scroll_position() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![make_entry("Post 1", Some("2024-01-01T00:00:00Z"))],
    );
    cache.save_feed(&feed, 0, None).unwrap();

    cache
      .set_entry_scroll_position(
        "https://example.com/rss",
        "Post 1",
        Some("2024-01-01T00:00:00Z"),
        17,
      )
      .unwrap();

    // Re-save the feed (simulating a refresh)
    cache.save_feed(&feed, 0, None).unwrap();

    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].entries[0].scroll_position, 17);
  }

  #[test]
  fn test_mark_entry_read_with_null_published() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![make_entry("Post No Date", None)],
    );
    cache.save_feed(&feed, 0, None).unwrap();

    cache
      .mark_entry_read("https://example.com/rss", "Post No Date", None)
      .unwrap();
    let feeds = cache.load_all_feeds().unwrap();
    assert!(feeds[0].entries[0].read);
  }

  #[test]
  fn test_has_feed() {
    let cache = FeedCache::new_in_memory().unwrap();
    assert!(!cache.has_feed("https://example.com/rss").unwrap());

    let feed = make_feed("https://example.com/rss", "Feed", vec![]);
    cache.save_feed(&feed, 0, None).unwrap();

    assert!(cache.has_feed("https://example.com/rss").unwrap());
    assert!(!cache.has_feed("https://other.com/rss").unwrap());
  }

  #[test]
  fn test_remove_dead_feeds() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed_a = make_feed("https://a.com/rss", "Feed A", vec![make_entry("A1", None)]);
    let feed_b = make_feed("https://b.com/rss", "Feed B", vec![make_entry("B1", None)]);
    let feed_c = make_feed("https://c.com/rss", "Feed C", vec![]);
    cache.save_feed(&feed_a, 0, None).unwrap();
    cache.save_feed(&feed_b, 1, None).unwrap();
    cache.save_feed(&feed_c, 2, None).unwrap();

    // Keep only A and C
    let removed = cache
      .remove_dead_feeds(&["https://a.com/rss", "https://c.com/rss"])
      .unwrap();
    assert_eq!(removed, 1);

    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds.len(), 2);
    let urls: Vec<&str> = feeds.iter().map(|f| f.url.as_str()).collect();
    assert!(urls.contains(&"https://a.com/rss"));
    assert!(urls.contains(&"https://c.com/rss"));
    assert!(!urls.contains(&"https://b.com/rss"));
  }

  #[test]
  fn test_remove_dead_feeds_cascades_entries() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![make_entry("Post 1", None)],
    );
    cache.save_feed(&feed, 0, None).unwrap();

    let removed = cache.remove_dead_feeds(&[]).unwrap();
    assert_eq!(removed, 1);

    let feeds = cache.load_all_feeds().unwrap();
    assert!(feeds.is_empty());
  }

  #[test]
  fn test_feed_ordering_by_position() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed_a = make_feed("https://a.com/rss", "Feed A", vec![]);
    let feed_b = make_feed("https://b.com/rss", "Feed B", vec![]);
    let feed_c = make_feed("https://c.com/rss", "Feed C", vec![]);

    // Save in reverse position order
    cache.save_feed(&feed_c, 2, None).unwrap();
    cache.save_feed(&feed_a, 0, None).unwrap();
    cache.save_feed(&feed_b, 1, None).unwrap();

    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].title, "Feed A");
    assert_eq!(feeds[1].title, "Feed B");
    assert_eq!(feeds[2].title, "Feed C");
  }

  #[test]
  fn test_entry_media_roundtrip() {
    let cache = FeedCache::new_in_memory().unwrap();
    let mut entry = make_entry("Post with media", Some("2024-01-01T00:00:00Z"));
    entry.media = Some("https://example.com/podcast.mp3".to_string());

    let feed = make_feed("https://example.com/rss", "Feed", vec![entry]);
    cache.save_feed(&feed, 0, None).unwrap();

    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(
      feeds[0].entries[0].media.as_deref(),
      Some("https://example.com/podcast.mp3")
    );
  }

  #[test]
  fn test_entry_links_roundtrip() {
    let cache = FeedCache::new_in_memory().unwrap();
    let mut entry = make_entry("Post with links", None);
    entry.links = vec![
      "https://example.com/1".to_string(),
      "https://example.com/2".to_string(),
    ];

    let feed = make_feed("https://example.com/rss", "Feed", vec![entry]);
    cache.save_feed(&feed, 0, None).unwrap();

    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].entries[0].links.len(), 2);
    assert_eq!(feeds[0].entries[0].links[0], "https://example.com/1");
    assert_eq!(feeds[0].entries[0].links[1], "https://example.com/2");
  }

  #[test]
  fn test_incremental_save_adds_new_entries() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed1 = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![make_entry("Post 1", Some("2024-01-01T00:00:00Z"))],
    );
    cache.save_feed(&feed1, 0, None).unwrap();

    // Second save adds a new entry, keeps the old one
    let feed2 = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z")),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z")),
      ],
    );
    cache.save_feed(&feed2, 0, None).unwrap();

    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].entries.len(), 2);
  }

  #[test]
  fn test_old_entries_preserved_when_gone_from_remote() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed1 = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z")),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z")),
      ],
    );
    cache.save_feed(&feed1, 0, None).unwrap();

    // Second save only has Post 2 (Post 1 aged out of remote feed)
    let feed2 = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![make_entry("Post 2", Some("2024-02-01T00:00:00Z"))],
    );
    cache.save_feed(&feed2, 0, None).unwrap();

    // Post 1 should still be in the cache
    let feeds = cache.load_all_feeds().unwrap();
    assert_eq!(feeds[0].entries.len(), 2);
  }

  #[test]
  fn test_mark_feed_read() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z")),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z")),
        make_entry("Post 3", None),
      ],
    );
    cache.save_feed(&feed, 0, None).unwrap();

    // Initially all unread
    let feeds = cache.load_all_feeds().unwrap();
    assert!(feeds[0].entries.iter().all(|e| !e.read));

    // Mark the whole feed as read
    cache.mark_feed_read("https://example.com/rss").unwrap();
    let feeds = cache.load_all_feeds().unwrap();
    assert!(feeds[0].entries.iter().all(|e| e.read));
  }

  #[test]
  fn test_mark_feed_read_nonexistent_feed() {
    let cache = FeedCache::new_in_memory().unwrap();
    // Should not error, just affect zero rows
    cache.mark_feed_read("https://nonexistent.com/rss").unwrap();
  }

  #[test]
  fn test_undone_delete_restores_state_and_survives_refetch() {
    let cache = FeedCache::new_in_memory().unwrap();
    let url = "https://example.com/rss";
    let entries = vec![make_entry("A", None), make_entry("B", None)];
    let feed = make_feed(url, "Feed", entries);
    cache.save_feed(&feed, 0, None).unwrap();
    let keys = [key("A", None), key("B", None)];

    cache
      .set_entries_flag(&keys[..1], EntryFlag::Starred, true)
      .unwrap();
    cache
      .set_entries_flag(&keys, EntryFlag::Deleted, true)
      .unwrap();
    assert!(cache.load_all_feeds().unwrap()[0].entries.is_empty());

    cache
      .set_entries_flag(&keys[..1], EntryFlag::Deleted, false)
      .unwrap();
    cache.save_feed(&feed, 0, None).unwrap();
    let entries = cache.load_feed_by_url(url).unwrap().unwrap().entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].title, "A");
    assert!(entries[0].starred);
  }

  #[test]
  fn test_favourites_survive_feed_removal() {
    let cache = FeedCache::new_in_memory().unwrap();
    let url = "https://example.com/rss";
    let feed = make_feed(
      url,
      "Feed",
      vec![
        make_entry("Fav", None),
        make_entry("Plain", None),
        make_entry("Deleted fav", None),
      ],
    );
    cache.save_feed(&feed, 0, None).unwrap();
    cache
      .set_entries_flag(
        &[key("Fav", None), key("Deleted fav", None)],
        EntryFlag::Starred,
        true,
      )
      .unwrap();
    cache
      .set_entries_flag(&[key("Deleted fav", None)], EntryFlag::Deleted, true)
      .unwrap();

    assert_eq!(cache.list_dead_feeds(&[]).unwrap().len(), 1);
    assert_eq!(cache.remove_dead_feeds(&["https://other"]).unwrap(), 1);

    let feeds = cache.load_all_feeds().unwrap();
    assert!(feeds[0].archived);
    assert_eq!(feeds[0].entries.len(), 1);
    assert_eq!(feeds[0].entries[0].title, "Fav");

    // Already archived: nothing left to clean up or count, but re-adding the
    // feed must fetch it again.
    assert!(cache.list_dead_feeds(&[]).unwrap().is_empty());
    assert_eq!(cache.remove_dead_feeds(&[]).unwrap(), 0);
    assert_eq!(cache.get_stats().unwrap().feed_count, 0);
    assert!(!cache.has_feed(url).unwrap());

    cache.save_feed(&feed, 0, None).unwrap();
    let feeds = cache.load_all_feeds().unwrap();
    assert!(!feeds[0].archived);
    assert_eq!(feeds[0].entries.len(), 3);
    let starred: Vec<&str> = feeds[0]
      .entries
      .iter()
      .filter(|e| e.starred)
      .map(|e| e.title.as_str())
      .collect();
    assert_eq!(starred, ["Fav"]);
  }

  #[test]
  fn test_archived_feed_is_removed_once_unstarred() {
    let cache = FeedCache::new_in_memory().unwrap();
    let feed = make_feed(
      "https://example.com/rss",
      "Feed",
      vec![make_entry("Fav", None)],
    );
    cache.save_feed(&feed, 0, None).unwrap();
    let keys = [key("Fav", None)];
    cache
      .set_entries_flag(&keys, EntryFlag::Starred, true)
      .unwrap();
    cache.remove_dead_feeds(&[]).unwrap();
    cache
      .set_entries_flag(&keys, EntryFlag::Starred, false)
      .unwrap();
    cache.remove_dead_feeds(&[]).unwrap();
    assert!(cache.load_all_feeds().unwrap().is_empty());
  }

  #[test]
  fn test_migrates_database_without_new_columns() {
    let conn = Connection::open_in_memory().unwrap();
    // Schema as of 0.2.3.
    conn
      .execute_batch(
        "CREATE TABLE feeds (
           id INTEGER PRIMARY KEY,
           url TEXT NOT NULL UNIQUE,
           title TEXT NOT NULL,
           last_fetched INTEGER NOT NULL,
           tags TEXT,
           position INTEGER NOT NULL DEFAULT 0,
           refresh_interval_secs INTEGER
         );
         CREATE TABLE entries (
           id INTEGER PRIMARY KEY,
           feed_id INTEGER NOT NULL,
           title TEXT NOT NULL,
           published TEXT,
           text TEXT NOT NULL,
           links TEXT NOT NULL,
           media TEXT NOT NULL,
           read INTEGER NOT NULL DEFAULT 0,
           scroll_position INTEGER NOT NULL DEFAULT 0,
           deleted INTEGER NOT NULL DEFAULT 0,
           FOREIGN KEY(feed_id) REFERENCES feeds(id) ON DELETE CASCADE
         );
         INSERT INTO feeds VALUES (1, 'https://example.com/rss', 'Feed', 0, NULL, 0, NULL);
         INSERT INTO entries VALUES (1, 1, 'Old', NULL, 'text', '[]', '', 1, 7, 0);",
      )
      .unwrap();
    FeedCache::init_schema(&conn).unwrap();
    // Running it again on a migrated database must be harmless.
    FeedCache::init_schema(&conn).unwrap();

    let feeds = FeedCache { conn }.load_all_feeds().unwrap();
    assert!(!feeds[0].archived);
    let entry = &feeds[0].entries[0];
    assert!(entry.read);
    assert!(!entry.starred);
    assert_eq!(entry.scroll_position, 7);
  }
}
