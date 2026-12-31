use super::types::{AppState, ListPane};
use super::App;
use crate::query;

impl App {
  // ─── Visible entry helpers ────────────────────────────────────────────────

  /// Query string behind the display feed at `idx`, if it is a query feed.
  pub(super) fn query_at(&self, idx: usize) -> Option<&str> {
    if !self.display_feeds.get(idx)?.is_query() {
      return None;
    }
    // An open query replaces the configured ones, which otherwise come first
    // in the list in config order.
    self
      .active_query
      .as_deref()
      .or_else(|| self.query_config.get(idx).map(|qf| qf.query.as_str()))
  }

  /// Whether read entries are hidden in the current feed.
  pub(super) fn hides_read(&self) -> bool {
    self.input.hide_read
      && !self
        .query_at(self.feed_index)
        .and_then(|q| query::parse_query(q).ok())
        .is_some_and(|query| query.overrides_hide_read())
  }

  /// Rebuild the cached visible-entry-indices vector.
  /// Must be called whenever `hide_read`, `feed_index`, or entry read-state changes.
  pub(super) fn invalidate_visible_indices(&mut self) {
    self.visible_indices_cache.clear();
    let hide_read = self.hides_read();
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    self.visible_indices_cache = df
      .entries(&self.feeds)
      .iter()
      .enumerate()
      .filter(|(_, e)| !hide_read || !e.read)
      .map(|(i, _)| i)
      .collect();

    // Deselect the entry table when there are no visible entries so that
    // the "No entries" placeholder row cannot be "opened" by pressing Enter.
    if self.visible_indices_cache.is_empty() && self.state == AppState::BrowsingEntries {
      self.entry_list_state.select(None);
    }

    // Marks must never outlive visibility: acting on them would otherwise
    // change entries the user cannot see.
    if !self.marked_entries.is_empty() {
      let visible = self.visible_entry_keys();
      self.marked_entries.retain(|key| visible.contains(key));
    }
  }

  /// Keep the entry selection inside the visible list after it changed size.
  pub(super) fn clamp_entry_selection(&mut self) {
    let len = self.visible_entry_indices().len();
    let selected = self.entry_list_state.selected().unwrap_or(0);
    self
      .entry_list_state
      .select((len > 0).then(|| selected.min(len - 1)));
  }

  /// Returns the cached visible (unfiltered) entry indices for the current feed.
  pub(super) fn visible_entry_indices(&self) -> &[usize] {
    &self.visible_indices_cache
  }

  /// Maps a visible (filtered) list position to the real entry index in the feed.
  pub(super) fn visible_to_real_entry_idx(&self, visible_idx: usize) -> Option<usize> {
    self.visible_indices_cache.get(visible_idx).copied()
  }

  /// Resolve the real entry index for the currently focused entry,
  /// regardless of whether we are in BrowsingEntries or ViewingEntry.
  pub(super) fn resolve_current_entry_idx(&self) -> Option<usize> {
    match self.state {
      AppState::ViewingEntry => self.input.current_entry_relative_index,
      _ => {
        let visible_idx = self.entry_list_state.selected()?;
        self.visible_to_real_entry_idx(visible_idx)
      }
    }
  }

  // ─── Navigation helpers ───────────────────────────────────────────────────

  pub(super) fn handle_up(&mut self) {
    match self.state {
      AppState::BrowsingFeeds => match self.list_pane {
        ListPane::Feeds => {
          if self.feed_index > 0 {
            self.feed_index -= 1;
            self.feed_list_state.select(Some(self.feed_index));
          }
        }
        ListPane::Tags => {
          if self.tag_index > 0 {
            self.tag_index -= 1;
            self.tag_list_state.select(Some(self.tag_index));
          }
        }
      },
      AppState::BrowsingEntries => {
        if let Some(selected) = self.entry_list_state.selected() {
          if selected > 0 {
            self.entry_list_state.select(Some(selected - 1));
          }
        }
      }
      AppState::ViewingEntry => {
        self.entry_scroll = self.entry_scroll.saturating_sub(1);
      }
    }
  }

  pub(super) fn handle_down(&mut self) {
    match self.state {
      AppState::BrowsingFeeds => match self.list_pane {
        ListPane::Feeds => {
          if self.feed_index + 1 < self.display_feeds.len() {
            self.feed_index += 1;
            self.feed_list_state.select(Some(self.feed_index));
          }
        }
        ListPane::Tags => {
          if self.tag_index + 1 < self.tag_list.len() {
            self.tag_index += 1;
            self.tag_list_state.select(Some(self.tag_index));
          }
        }
      },
      AppState::BrowsingEntries => {
        if let Some(selected) = self.entry_list_state.selected() {
          let len = self.visible_entry_indices().len();
          if selected + 1 < len {
            self.entry_list_state.select(Some(selected + 1));
          }
        }
      }
      AppState::ViewingEntry => {
        self.entry_scroll = self.entry_scroll.saturating_add(1);
      }
    }
  }

  pub(super) fn handle_go_top(&mut self) {
    match self.state {
      AppState::BrowsingFeeds => match self.list_pane {
        ListPane::Feeds => {
          self.feed_index = 0;
          self.feed_list_state.select(Some(0));
        }
        ListPane::Tags => {
          self.tag_index = 0;
          self.tag_list_state.select(Some(0));
        }
      },
      AppState::BrowsingEntries => {
        self.entry_list_state.select(Some(0));
      }
      AppState::ViewingEntry => {
        self.entry_scroll = 0;
      }
    }
  }

  pub(super) fn handle_go_bottom(&mut self) {
    match self.state {
      AppState::BrowsingFeeds => match self.list_pane {
        ListPane::Feeds => {
          let last = self.display_feeds.len().saturating_sub(1);
          self.feed_index = last;
          self.feed_list_state.select(Some(last));
        }
        ListPane::Tags => {
          let last = self.tag_list.len().saturating_sub(1);
          self.tag_index = last;
          self.tag_list_state.select(Some(last));
        }
      },
      AppState::BrowsingEntries => {
        let last = self.visible_entry_indices().len().saturating_sub(1);
        self.entry_list_state.select(Some(last));
      }
      AppState::ViewingEntry => {
        // Set to usize::MAX; the render fn clamps it to max_scroll automatically
        self.entry_scroll = usize::MAX;
      }
    }
  }

  /// Jump the entry scroll to the heading currently selected in the table
  /// of contents popup.
  pub(super) fn jump_to_toc_selection(&mut self) {
    let rows = self.entry_render_cache.heading_rows();
    if rows.is_empty() {
      return;
    }
    let idx = self.toc_selected.min(rows.len() - 1);
    self.entry_scroll = rows[idx];
  }

  pub(super) fn handle_enter(&mut self) {
    match self.state {
      AppState::BrowsingFeeds => match self.list_pane {
        ListPane::Feeds => {
          self.input.clear_search();
          self.previous_list_pane = ListPane::Feeds;
          self.state = AppState::BrowsingEntries;
          self.invalidate_visible_indices();
          if !self.visible_entry_indices().is_empty() {
            self.entry_list_state.select(Some(0));
          }
        }
        ListPane::Tags => {
          if let Some((tag_name, _)) = self.tag_list.get(self.tag_index) {
            self.open_query(format!("tags:{}", tag_name));
          }
        }
      },
      AppState::BrowsingEntries => {
        self.input.clear_search();
        if self.visible_entry_indices().is_empty() {
          return;
        }
        if let Some(real_idx) = self.resolve_current_entry_idx() {
          self.open_entry(real_idx);
        }
      }
      AppState::ViewingEntry => {}
    }
  }

  /// Show an entry of the current feed in the reader.
  fn open_entry(&mut self, real_idx: usize) {
    self.input.current_entry_relative_index = Some(real_idx);
    self.state = AppState::ViewingEntry;
    // Resume at the entry's persisted scroll position rather than the top.
    self.entry_scroll = self
      .display_feeds
      .get(self.feed_index)
      .and_then(|df| df.entries(&self.feeds).get(real_idx))
      .map(|e| e.scroll_position)
      .unwrap_or(0);
    // Recomputed by the next render before any bottom-of-entry check runs.
    self.entry_max_scroll = 0;
    // Kick off background fetches for any inline images in this entry.
    if self.show_images {
      self.queue_entry_images();
    }
  }

  /// Move the reader to the next or previous visible entry.
  pub(super) fn step_entry(&mut self, forward: bool) {
    let Some(current) = self.input.current_entry_relative_index else {
      return;
    };
    // The open entry itself may be hidden by now (just read, with read entries
    // hidden), so look for its nearest visible neighbour instead of its position.
    let visible = self.visible_entry_indices();
    let position = if forward {
      visible.iter().position(|&idx| idx > current)
    } else {
      visible.iter().rposition(|&idx| idx < current)
    };
    let Some(position) = position else {
      return;
    };
    let real_idx = visible[position];
    self.persist_current_entry_scroll();
    self.entry_list_state.select(Some(position));
    self.open_entry(real_idx);
  }

  /// Move half a screen up or down.
  pub(super) fn handle_half_page(&mut self, down: bool) {
    let rows = usize::from(self.viewport_height / 2).max(1);
    let step = |position: usize, len: usize| {
      if down {
        (position + rows).min(len.saturating_sub(1))
      } else {
        position.saturating_sub(rows)
      }
    };
    match self.state {
      AppState::BrowsingFeeds => match self.list_pane {
        ListPane::Feeds => {
          self.feed_index = step(self.feed_index, self.display_feeds.len());
          self.feed_list_state.select(Some(self.feed_index));
        }
        ListPane::Tags => {
          self.tag_index = step(self.tag_index, self.tag_list.len());
          self.tag_list_state.select(Some(self.tag_index));
        }
      },
      AppState::BrowsingEntries => {
        if let Some(selected) = self.entry_list_state.selected() {
          let position = step(selected, self.visible_entry_indices().len());
          self.entry_list_state.select(Some(position));
        }
      }
      AppState::ViewingEntry => {
        self.entry_scroll = if down {
          self.entry_scroll.saturating_add(rows)
        } else {
          self.entry_scroll.saturating_sub(rows)
        };
      }
    }
  }

  /// Show the results of `query` as an entry list.
  pub(super) fn open_query(&mut self, query: String) {
    self.input.clear_search();
    self.marked_entries.clear();
    if self.state == AppState::BrowsingFeeds {
      self.previous_list_pane = self.list_pane;
    }
    if self.active_query.is_none() {
      self.query_return_feed = self.feed_index;
    }
    self.active_query = Some(query);
    self.feed_index = 0;
    self.feed_list_state.select(Some(0));
    self.state = AppState::BrowsingEntries;
    self.list_pane = ListPane::Feeds;
    self.rebuild_display_feeds();
    self.entry_list_state.select(None);
    self.clamp_entry_selection();
  }

  /// Close every popup that belongs to the open entry.
  pub(super) fn close_entry_popups(&mut self) {
    self.show_links_popup = false;
    self.links_scroll = 0;
    self.links_selected = 0;
    self.show_images_popup = false;
    self.images_scroll = 0;
    self.images_selected = 0;
    self.image_viewer = None;
    self.show_toc_popup = false;
    self.toc_scroll = 0;
    self.toc_selected = 0;
    self.show_save_popup = false;
    self.save_entry_form.clear();
  }

  pub(super) fn handle_back(&mut self) {
    match self.state {
      AppState::ViewingEntry => {
        // Must run before clearing current_entry_relative_index — it's
        // needed to resolve which entry to persist the scroll position for.
        self.persist_current_entry_scroll();
        let closed = self.input.current_entry_relative_index.take();
        self.close_entry_popups();
        self.state = AppState::BrowsingEntries;
        // Entries are no longer marked read on open — bottom-detection while
        // viewing may have just marked one read, which can shrink the
        // visible list under hide_read. Re-clamp the selection.
        self.invalidate_visible_indices();
        let position = self
          .visible_entry_indices()
          .iter()
          .position(|&idx| Some(idx) == closed);
        match position {
          Some(position) => self.entry_list_state.select(Some(position)),
          None => self.clamp_entry_selection(),
        }
      }
      AppState::BrowsingEntries => {
        self.input.clear_search();
        self.marked_entries.clear();
        let was_query = self.active_query.take().is_some();
        self.rebuild_display_feeds();
        if was_query {
          let last = self.display_feeds.len().saturating_sub(1);
          self.feed_index = self.query_return_feed.min(last);
          self.feed_list_state.select(Some(self.feed_index));
        }
        self.list_pane = self.previous_list_pane;
        self.state = AppState::BrowsingFeeds;
      }
      AppState::BrowsingFeeds => {}
    }
  }
}
