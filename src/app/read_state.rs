use super::types::{AppState, DisplayFeed, PendingDelete};
use super::App;
use crate::cache::EntryFlag;
use crate::feeds::{EntryKey, FeedEntry};
use std::collections::HashSet;

impl App {
  // ─── Entry lookup ─────────────────────────────────────────────────────────

  /// Find the canonical copy of an entry: `(feed_vec_idx, entry_vec_idx)`.
  pub(super) fn locate_entry(&self, key: &EntryKey) -> Option<(usize, usize)> {
    let feed_idx = self.feeds.iter().position(|f| f.url == key.feed_url)?;
    let entry_idx = self.feeds[feed_idx]
      .entries
      .iter()
      .position(|e| key.matches(&key.feed_url, e))?;
    Some((feed_idx, entry_idx))
  }

  fn canonical_entry(&self, key: &EntryKey) -> Option<&FeedEntry> {
    let (feed_idx, entry_idx) = self.locate_entry(key)?;
    self.feeds[feed_idx].entries.get(entry_idx)
  }

  /// Identity of the entry open in the reader.
  fn open_entry_key(&self) -> Option<EntryKey> {
    self
      .display_feeds
      .get(self.feed_index)?
      .entry_key(&self.feeds, self.input.current_entry_relative_index?)
  }

  /// Entries that an action key applies to: the open entry in the reader, the
  /// marked entries in the list, or the selected one if none are marked.
  fn action_targets(&self) -> Vec<EntryKey> {
    match self.state {
      AppState::BrowsingFeeds => Vec::new(),
      AppState::ViewingEntry => self.open_entry_key().into_iter().collect(),
      AppState::BrowsingEntries if !self.marked_entries.is_empty() => {
        self.marked_entries.iter().cloned().collect()
      }
      AppState::BrowsingEntries => self
        .resolve_current_entry_idx()
        .and_then(|idx| {
          self
            .display_feeds
            .get(self.feed_index)?
            .entry_key(&self.feeds, idx)
        })
        .into_iter()
        .collect(),
    }
  }

  /// Apply `update` to the in-memory copies of `keys`: the canonical entries in
  /// `self.feeds` and any clones held by query `DisplayFeed`s.
  ///
  /// Query membership is deliberately not recomputed, so an entry does not
  /// vanish from a `+unread` view the moment it is read.
  fn update_entries(&mut self, keys: &[EntryKey], update: impl Fn(&mut FeedEntry)) {
    let keys: HashSet<(&str, &str, Option<&str>)> = keys.iter().map(key_ref).collect();
    for feed in &mut self.feeds {
      for entry in &mut feed.entries {
        if keys.contains(&(&feed.url, &entry.title, entry.published.as_deref())) {
          update(entry);
        }
      }
    }
    for df in &mut self.display_feeds {
      if let DisplayFeed::Query { entries, .. } = df {
        for entry in entries {
          if keys.contains(&query_entry_ref(entry)) {
            update(entry);
          }
        }
      }
    }
  }

  // ─── Marks ────────────────────────────────────────────────────────────────

  /// Mark or unmark the selected entry, then move down.
  pub(super) fn toggle_mark(&mut self) {
    let key = self.resolve_current_entry_idx().and_then(|idx| {
      self
        .display_feeds
        .get(self.feed_index)?
        .entry_key(&self.feeds, idx)
    });
    if let Some(key) = key {
      if !self.marked_entries.remove(&key) {
        self.marked_entries.insert(key);
      }
      self.handle_down();
    }
  }

  /// Mark every visible entry, or unmark all if they already are.
  pub(super) fn toggle_mark_all(&mut self) {
    let visible = self.visible_entry_keys();
    if self.marked_entries == visible {
      self.marked_entries.clear();
    } else {
      self.marked_entries = visible;
    }
  }

  pub(super) fn visible_entry_keys(&self) -> HashSet<EntryKey> {
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return HashSet::new();
    };
    self
      .visible_entry_indices()
      .iter()
      .filter_map(|&idx| df.entry_key(&self.feeds, idx))
      .collect()
  }

  // ─── Read and favourite state ─────────────────────────────────────────────

  /// Mark the targets read, or unread if they all are read already.
  pub(super) fn toggle_read(&mut self) {
    let keys = self.action_targets();
    if keys.is_empty() {
      return;
    }
    let read = keys
      .iter()
      .any(|key| self.canonical_entry(key).is_some_and(|e| !e.read));

    if let Err(e) = self.cache.set_entries_flag(&keys, EntryFlag::Read, read) {
      self.push_error("Cache", format!("Failed to toggle entry read state: {}", e));
      return;
    }
    self.update_entries(&keys, |entry| entry.read = read);

    // Manually marking an entry unread means "I haven't read this" — clear
    // any saved reading progress too, otherwise reopening it would resume
    // at/past the bottom and the next render's bottom-detection would
    // immediately flip it back to read.
    if !read {
      for key in &keys {
        self.save_scroll_position(key, 0);
      }
      if self.state == AppState::ViewingEntry {
        self.entry_scroll = 0;
      }
    }

    self.invalidate_visible_indices();
    self.clamp_entry_selection();
  }

  /// Make the targets favourites, or stop that if they all are already.
  pub(super) fn toggle_starred(&mut self) {
    let keys = self.action_targets();
    if keys.is_empty() {
      return;
    }
    let starred = keys
      .iter()
      .any(|key| self.canonical_entry(key).is_some_and(|e| !e.starred));

    if let Err(e) = self
      .cache
      .set_entries_flag(&keys, EntryFlag::Starred, starred)
    {
      self.push_error("Cache", format!("Failed to toggle favourite: {}", e));
      return;
    }
    self.update_entries(&keys, |entry| entry.starred = starred);
  }

  /// Mark the open entry read. Called when the reader reaches its bottom.
  pub(super) fn mark_open_entry_read(&mut self) {
    let already_read = self
      .input
      .current_entry_relative_index
      .and_then(|idx| {
        self
          .display_feeds
          .get(self.feed_index)?
          .entries(&self.feeds)
          .get(idx)
      })
      .is_none_or(|entry| entry.read);
    if already_read {
      return;
    }
    let Some(key) = self.open_entry_key() else {
      return;
    };

    if let Err(e) = self
      .cache
      .mark_entry_read(&key.feed_url, &key.title, key.published.as_deref())
    {
      self.push_error("Cache", format!("Failed to mark entry read: {}", e));
      return;
    }
    self.update_entries(&[key], |entry| entry.read = true);
    self.invalidate_visible_indices();
  }

  // ─── Scroll position ──────────────────────────────────────────────────────

  fn save_scroll_position(&mut self, key: &EntryKey, position: usize) {
    if self
      .canonical_entry(key)
      .is_none_or(|e| e.scroll_position == position)
    {
      return;
    }
    if let Err(e) = self.cache.set_entry_scroll_position(
      &key.feed_url,
      &key.title,
      key.published.as_deref(),
      position,
    ) {
      self.push_error("Cache", format!("Failed to persist scroll position: {}", e));
    }
    self.update_entries(std::slice::from_ref(key), |entry| {
      entry.scroll_position = position
    });
  }

  /// Persist the currently open entry's live scroll position to the cache
  /// and sync it into in-memory state. Called on leaving the entry (back or
  /// quit), not on every scroll tick, to avoid hitting SQLite per keypress.
  pub(super) fn persist_current_entry_scroll(&mut self) {
    if let Some(key) = self.open_entry_key() {
      self.save_scroll_position(&key, self.entry_scroll.min(self.entry_max_scroll));
    }
  }

  // ─── Deleting ─────────────────────────────────────────────────────────────

  /// Show the confirmation popup for deleting the targeted entries.
  pub(super) fn request_delete(&mut self) {
    let mut keys = self.action_targets();
    // Entries can be gone already, e.g. after a failed cache reload.
    keys.retain(|key| self.locate_entry(key).is_some());
    let starred = keys
      .iter()
      .filter(|key| self.canonical_entry(key).is_some_and(|e| e.starred))
      .count();
    let message = match (keys.as_slice(), starred) {
      ([], _) => return,
      ([key], 0) => format!("Delete \"{}\"?", key.title),
      ([key], _) => format!("Delete favourite \"{}\"?", key.title),
      (_, 0) => format!("Delete {} entries?", keys.len()),
      (_, 1) => format!("Delete {} entries (1 favourite)?", keys.len()),
      (_, n) => format!("Delete {} entries ({} favourites)?", keys.len(), n),
    };
    self.pending_delete = Some(PendingDelete { keys, message });
  }

  /// Remove entries from the cache and in-memory state, remembering them for
  /// undo. Called after the user confirms with 'y' in the delete popup.
  pub(super) fn delete_entries(&mut self, keys: Vec<EntryKey>) {
    if let Err(e) = self.cache.set_entries_flag(&keys, EntryFlag::Deleted, true) {
      self.push_error("Cache", format!("Failed to delete: {}", e));
      return;
    }

    let deleted: HashSet<(&str, &str, Option<&str>)> = keys.iter().map(key_ref).collect();
    for feed in &mut self.feeds {
      let url = feed.url.as_str();
      feed
        .entries
        .retain(|e| !deleted.contains(&(url, &e.title, e.published.as_deref())));
    }
    for df in &mut self.display_feeds {
      if let DisplayFeed::Query { entries, .. } = df {
        entries.retain(|e| !deleted.contains(&query_entry_ref(e)));
      }
    }
    self.deleted_batches.push(keys);
    self.marked_entries.clear();

    // Leaving the entry viewer — can't keep viewing a deleted entry.
    if self.state == AppState::ViewingEntry {
      self.input.current_entry_relative_index = None;
      self.state = AppState::BrowsingEntries;
    }

    self.invalidate_visible_indices();
    self.clamp_entry_selection();
  }

  /// Bring back the entries removed by the most recent delete.
  pub(super) fn undo_delete(&mut self) {
    let Some(keys) = self.deleted_batches.pop() else {
      return;
    };
    if let Err(e) = self
      .cache
      .set_entries_flag(&keys, EntryFlag::Deleted, false)
    {
      self.push_error("Cache", format!("Failed to undo delete: {}", e));
      self.deleted_batches.push(keys);
      return;
    }

    let anchor = self.view_anchor();
    let urls: HashSet<&str> = keys.iter().map(|key| key.feed_url.as_str()).collect();
    for url in urls {
      match self.cache.load_feed_by_url(url) {
        Ok(Some(restored)) => {
          if let Some(feed) = self.feeds.iter_mut().find(|f| f.url == url) {
            *feed = restored;
          }
        }
        // The feed was removed since, and its entries with it.
        Ok(None) => {}
        Err(e) => self.push_error("Cache", format!("Failed to reload feed: {}", e)),
      }
    }
    self.rebuild_display_feeds();
    self.restore_view(anchor);
  }

  // ─── Whole feeds ──────────────────────────────────────────────────────────

  /// Show the confirmation popup for marking the currently focused feed as read.
  pub(super) fn request_mark_feed_read(&mut self) {
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    let name = df.title(&self.feeds).to_string();
    if df.entries(&self.feeds).is_empty() {
      return;
    }
    self.confirm_feed_name = name;
    self.show_confirm_popup = true;
  }

  /// Actually mark every entry of the focused feed as read.
  /// Called after the user confirms with 'y' in the popup.
  pub(super) fn mark_current_feed_read(&mut self) {
    self.confirm_feed_name.clear();
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    let keys: Vec<EntryKey> = (0..df.entries(&self.feeds).len())
      .filter_map(|idx| df.entry_key(&self.feeds, idx))
      .collect();

    let result = match df {
      DisplayFeed::Regular(i) => self.cache.mark_feed_read(&self.feeds[*i].url),
      DisplayFeed::Query { .. } => self.cache.set_entries_flag(&keys, EntryFlag::Read, true),
    };
    if let Err(e) = result {
      self.push_error("Cache", format!("Failed to mark feed as read: {}", e));
      return;
    }

    let anchor = self.view_anchor();
    self.update_entries(&keys, |entry| entry.read = true);
    self.rebuild_display_feeds();
    self.restore_view(anchor);
  }
}

fn key_ref(key: &EntryKey) -> (&str, &str, Option<&str>) {
  (&key.feed_url, &key.title, key.published.as_deref())
}

/// Same as [`key_ref`], for an entry owned by a query `DisplayFeed`.
fn query_entry_ref(entry: &FeedEntry) -> (&str, &str, Option<&str>) {
  (
    entry.feed_url.as_deref().unwrap_or_default(),
    &entry.title,
    entry.published.as_deref(),
  )
}
