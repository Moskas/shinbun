use super::types::{AppState, DisplayFeed, ListPane, ViewAnchor};
use super::App;
use crate::query;

/// Query behind the Favourites view.
pub(super) const FAVOURITES_QUERY: &str = "+starred";

impl App {
  /// Build a sorted list of unique tags with their feed counts.
  pub(super) fn build_tag_list(feeds: &[crate::feeds::Feed]) -> Vec<(String, usize)> {
    use std::collections::HashMap;
    let mut tag_counts: HashMap<String, usize> = HashMap::new();

    for feed in feeds.iter().filter(|f| !f.archived) {
      if let Some(tags) = &feed.tags {
        for tag in tags {
          *tag_counts.entry(tag.clone()).or_insert(0) += 1;
        }
      }
    }

    let mut tags: Vec<(String, usize)> = tag_counts.into_iter().collect();
    tags.sort_by_key(|a| a.0.to_lowercase());
    tags
  }

  /// Regular feeds as plain indices — no Feed data is cloned. Archived feeds
  /// only exist for their favourites and are not listed.
  fn regular_display_feeds(
    feeds: &[crate::feeds::Feed],
  ) -> impl Iterator<Item = DisplayFeed> + use<'_> {
    feeds
      .iter()
      .enumerate()
      .filter(|(_, feed)| !feed.archived)
      .map(|(i, _)| DisplayFeed::Regular(i))
  }

  /// Build display feeds from the canonical feed list: configured queries
  /// first, then regular feeds.
  ///
  /// Query feeds must own their aggregated entry list (cross-feed aggregation).
  /// Queries that do not parse are shown empty; `App::new` reports them.
  pub(super) fn build_display_feeds(
    feeds: &[crate::feeds::Feed],
    query_config: &[crate::config::QueryFeed],
  ) -> Vec<DisplayFeed> {
    query_config
      .iter()
      .map(|qf| DisplayFeed::Query {
        name: qf.name.clone(), // owned String required by the enum variant
        entries: query::apply_query(feeds, &qf.query).unwrap_or_default(),
      })
      .chain(Self::regular_display_feeds(feeds))
      .collect()
  }

  /// Build display feeds with the results of `query` first, in place of the
  /// configured queries.
  fn build_display_feeds_with_query(feeds: &[crate::feeds::Feed], query: &str) -> Vec<DisplayFeed> {
    let name = if query == FAVOURITES_QUERY {
      "Favourites"
    } else {
      query.strip_prefix("tags:").unwrap_or(query)
    };
    std::iter::once(DisplayFeed::Query {
      name: name.to_string(),
      entries: query::apply_query(feeds, query).unwrap_or_default(),
    })
    .chain(Self::regular_display_feeds(feeds))
    .collect()
  }

  /// Rebuild display feeds, freeing the old allocation before building the new one.
  ///
  /// If a query view is currently open, it is rebuilt instead of the standard
  /// view so that background feed refreshes do not destroy it.
  ///
  /// List positions may change; wrap calls in [`Self::view_anchor`] and
  /// [`Self::restore_view`] unless the selection is reset anyway.
  pub(super) fn rebuild_display_feeds(&mut self) {
    self.display_feeds.clear();
    self.tag_list = Self::build_tag_list(&self.feeds);
    self.display_feeds = match &self.active_query {
      Some(query) => Self::build_display_feeds_with_query(&self.feeds, query),
      None => Self::build_display_feeds(&self.feeds, &self.query_config),
    };
    self.invalidate_visible_indices();
  }

  /// Capture what is selected and open. Must be called before `self.feeds`
  /// changes, because the lists refer to it by position.
  pub(super) fn view_anchor(&self) -> ViewAnchor {
    let display_feed = self.display_feeds.get(self.feed_index);
    let key = |idx: usize| display_feed?.entry_key(&self.feeds, idx);
    ViewAnchor {
      feed_url: match display_feed {
        Some(DisplayFeed::Regular(i)) => self.feeds.get(*i).map(|f| f.url.clone()),
        _ => None,
      },
      selected: self
        .entry_list_state
        .selected()
        .and_then(|visible_idx| self.visible_to_real_entry_idx(visible_idx))
        .and_then(key),
      open: self.input.current_entry_relative_index.and_then(key),
    }
  }

  /// Point the selection and the reader back at what `anchor` recorded.
  /// Call after `rebuild_display_feeds`.
  pub(super) fn restore_view(&mut self, anchor: ViewAnchor) {
    if let Some(url) = &anchor.feed_url {
      let position = self.display_feeds.iter().position(
        |df| matches!(df, DisplayFeed::Regular(i) if self.feeds.get(*i).is_some_and(|f| f.url == *url)),
      );
      if let Some(position) = position {
        self.feed_index = position;
      } else {
        // The feed is gone, so there is nothing left to browse or read.
        self.close_entry_popups();
        self.marked_entries.clear();
        self.feed_index = self
          .feed_index
          .min(self.display_feeds.len().saturating_sub(1));
        self.input.current_entry_relative_index = None;
        self.state = AppState::BrowsingFeeds;
      }
      if self.list_pane == ListPane::Feeds {
        self.feed_list_state.select(Some(self.feed_index));
      }
    }

    if self.state == AppState::ViewingEntry {
      self.input.current_entry_relative_index =
        anchor.open.as_ref().and_then(|key| self.find_or_pin(key));
      if self.input.current_entry_relative_index.is_none() {
        self.close_entry_popups();
        self.state = AppState::BrowsingEntries;
      }
    }

    self.invalidate_visible_indices();
    if self.state != AppState::BrowsingFeeds {
      let selected = anchor.selected.and_then(|key| {
        let df = self.display_feeds.get(self.feed_index)?;
        self
          .visible_entry_indices()
          .iter()
          .position(|&idx| df.entry_key(&self.feeds, idx).as_ref() == Some(&key))
      });
      match selected {
        Some(position) => self.entry_list_state.select(Some(position)),
        None => self.clamp_entry_selection(),
      }
    }
  }

  /// Find an entry in the open feed. If a query no longer matches it (it was
  /// just read in a `+unread` view, say), put it back so that the reader is
  /// not pulled away; it disappears with the first rebuild after closing.
  fn find_or_pin(&mut self, key: &crate::feeds::EntryKey) -> Option<usize> {
    let find = |app: &Self| {
      let df = app.display_feeds.get(app.feed_index)?;
      let feed_url = match df {
        DisplayFeed::Regular(i) => Some(app.feeds.get(*i)?.url.as_str()),
        DisplayFeed::Query { .. } => None,
      };
      df.entries(&app.feeds).iter().position(|e| {
        feed_url
          .or(e.feed_url.as_deref())
          .is_some_and(|url| key.matches(url, e))
      })
    };
    if let Some(idx) = find(self) {
      return Some(idx);
    }
    let (feed_idx, entry_idx) = self.locate_entry(key)?;
    let feed = &self.feeds[feed_idx];
    if let Some(DisplayFeed::Query { entries, .. }) = self.display_feeds.get_mut(self.feed_index) {
      entries.push(query::entry_with_source(feed, &feed.entries[entry_idx]));
      query::sort_entries_by_published_desc(entries);
    }
    find(self)
  }
}

#[cfg(test)]
mod tests {
  use super::super::types::DisplayFeed;
  use super::App;
  use crate::config::QueryFeed;
  use crate::feeds::{Feed, FeedEntry};

  fn make_entry(title: &str, published: Option<&str>, read: bool) -> FeedEntry {
    FeedEntry {
      title: title.to_string(),
      published: published.map(|s| s.to_string()),
      text: String::new(),
      links: vec![],
      media: None,
      feed_title: None,
      feed_url: None,
      read,
      scroll_position: 0,
      starred: false,
    }
  }

  fn make_feed(url: &str, title: &str, entries: Vec<FeedEntry>) -> Feed {
    Feed {
      url: url.to_string(),
      archived: false,
      title: title.to_string(),
      entries,
      tags: None,
    }
  }

  #[test]
  fn test_build_display_feeds_no_queries() {
    let feeds = vec![
      make_feed("http://a.com", "Feed A", vec![]),
      make_feed("http://b.com", "Feed B", vec![]),
    ];
    let queries: Vec<QueryFeed> = vec![];
    let display = App::build_display_feeds(&feeds, &queries);
    assert_eq!(display.len(), 2);
    assert!(matches!(display[0], DisplayFeed::Regular(0)));
    assert!(matches!(display[1], DisplayFeed::Regular(1)));
  }

  #[test]
  fn test_build_display_feeds_with_queries() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut feed_with_tags = feeds[0].clone();
    feed_with_tags.tags = Some(vec!["blog".to_string()]);
    let feeds = vec![feed_with_tags];

    let queries = vec![QueryFeed {
      name: "All Blogs".to_string(),
      query: "tags:blog".to_string(),
    }];

    let display = App::build_display_feeds(&feeds, &queries);
    // Query feeds come first, then regular feeds
    assert_eq!(display.len(), 2);
    assert!(display[0].is_query());
    assert_eq!(display[0].title(&feeds), "All Blogs");
    assert!(!display[1].is_query());
  }

  #[test]
  fn test_build_display_feeds_empty() {
    let feeds: Vec<Feed> = vec![];
    let queries: Vec<QueryFeed> = vec![];
    let display = App::build_display_feeds(&feeds, &queries);
    assert!(display.is_empty());
  }
}
