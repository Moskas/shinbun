pub mod actions;
pub mod display;
pub mod image_viewer;
pub mod input;
pub mod loading;
pub mod navigation;
pub mod read_state;
pub mod search;
pub mod types;

pub use input::{AddFeedField, AddFeedForm, InputState, SaveEntryForm, TextInput};
pub use loading::LoadingState;
pub use types::*;

use crate::cache::FeedCache;
use crate::config::{Feed as FeedConfig, GeneralConfig, QueryFeed, UiConfig};
use crate::feeds::{self, EntryKey, Feed};
use crate::image_cache::{DecodedImage, DiskImageCache};
use crate::query;
use crate::theme::Theme;
use crate::views::{entry_view, feeds_list_view, help_view, images_view, links_view, toc_view};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use ratatui::prelude::*;
use ratatui::widgets::TableState;
use ratatui_image::picker::Picker;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Semaphore};

pub struct App {
  pub(crate) feeds: Vec<Feed>,
  pub(crate) display_feeds: Vec<DisplayFeed>,
  pub(crate) feed_config: Vec<FeedConfig>,
  pub(crate) query_config: Vec<QueryFeed>,
  /// Path `feeds.toml` is written to when feeds are added/removed. Injected
  /// rather than resolved internally so tests can point it at a temp dir
  /// instead of the real user config directory.
  pub(crate) feeds_path: std::path::PathBuf,
  pub(crate) feed_index: usize,
  pub(crate) feed_list_state: TableState,
  pub(crate) entry_list_state: TableState,
  pub(crate) state: AppState,
  pub(crate) list_pane: ListPane,
  pub(crate) previous_list_pane: ListPane,
  pub(crate) tag_list: Vec<(String, usize)>,
  pub(crate) tag_index: usize,
  pub(crate) tag_list_state: TableState,
  pub(crate) entry_scroll: usize,
  /// `max_scroll` computed by the most recent entry-view render, used to
  /// detect "reached the bottom" and to clamp a persisted scroll position.
  pub(crate) entry_max_scroll: usize,
  pub(crate) general_config: GeneralConfig,
  pub(crate) ui_config: UiConfig,
  pub(crate) exit: bool,
  pub(crate) feed_tx: mpsc::UnboundedSender<FeedUpdate>,
  pub(crate) loading_state: LoadingState,
  pub(crate) current_feed: Option<String>,
  pub(crate) feed_errors: Vec<FeedError>,
  pub(crate) show_error_popup: bool,
  pub(crate) error_scroll: usize,
  pub(crate) show_help_popup: bool,
  pub(crate) help_scroll: usize,
  pub(crate) show_links_popup: bool,
  pub(crate) links_scroll: usize,
  pub(crate) links_selected: usize,
  /// Image list popup (`Z`), modelled on the links popup.
  pub(crate) show_images_popup: bool,
  pub(crate) images_scroll: usize,
  pub(crate) images_selected: usize,
  /// Full-screen image viewer (`z`), when open.
  pub(crate) image_viewer: Option<image_viewer::ImageViewer>,
  pub(crate) show_toc_popup: bool,
  pub(crate) toc_scroll: usize,
  pub(crate) toc_selected: usize,
  pub(crate) show_confirm_popup: bool,
  pub(crate) confirm_feed_name: String,
  /// Entries the delete popup is asking about; the popup is open while set.
  pub(crate) pending_delete: Option<PendingDelete>,
  /// Entries marked in the entry list for the next action.
  pub(crate) marked_entries: HashSet<EntryKey>,
  /// Batches deleted this session, most recent last, for undo.
  pub(crate) deleted_batches: Vec<Vec<EntryKey>>,
  pub(crate) show_add_feed_popup: bool,
  pub(crate) add_feed_form: AddFeedForm,
  pub(crate) show_save_popup: bool,
  pub(crate) save_entry_form: SaveEntryForm,
  pub(crate) input: InputState,
  pub(crate) cache: FeedCache,
  pub(crate) theme: Theme,
  /// Query behind the entry list when it was opened from the tags pane, the
  /// Favourites key or the query prompt, so that `rebuild_display_feeds` can
  /// preserve the view across background feed refreshes.
  pub(crate) active_query: Option<String>,
  /// `feed_index` to return to when the active query is closed.
  pub(crate) query_return_feed: usize,
  /// Approximate number of content rows in the last render, for half-page moves.
  pub(crate) viewport_height: u16,
  /// Cached visible (unfiltered) entry indices for the currently selected feed.
  /// Invalidated whenever `hide_read`, `feed_index`, or entry data changes.
  pub(crate) visible_indices_cache: Vec<usize>,
  /// Tracks whether the display state has changed since the last render.
  /// When `false` and no animation is running, the main loop can skip
  /// the expensive `terminal.draw()` call to save CPU.
  pub(crate) dirty: bool,
  /// Protocol picker for terminal image rendering (Kitty, Sixel, halfblocks fallback).
  pub(crate) picker: Picker,
  /// Cache of decoded images keyed by URL.
  pub(crate) image_cache: HashMap<String, DecodedImage>,
  /// On-disk cache of raw image bytes, so images are not re-downloaded on
  /// every run.
  pub(crate) image_disk_cache: DiskImageCache,
  /// URLs with an in-flight image fetch, so an entry is not re-queued while
  /// its images are still downloading.
  pub(crate) image_pending: HashSet<String>,
  /// URLs whose fetch failed; they are not retried this session to avoid
  /// hammering slow or broken links, and only reported once.
  pub(crate) image_failed: HashSet<String>,
  /// Last error for each failed image URL, shown in the image viewer.
  pub(crate) image_errors: HashMap<String, String>,
  /// Limits concurrent image downloads/decodes to keep slow hardware usable.
  pub(crate) image_semaphore: Arc<Semaphore>,
  /// Cached entry-view segment layout; rebuilt when entry/width change.
  pub(crate) entry_render_cache: entry_view::EntryRenderCache,
  /// Runtime toggle for image rendering; initialized from ui_config.show_images.
  pub(crate) show_images: bool,
  /// Runtime toggle for compact mode; initialized from ui_config.compact_mode.
  pub(crate) compact_mode: bool,
  /// Start of the shared playback clock for animated images.
  pub(crate) animation_epoch: Instant,
  /// Playback position held while an overlay covers the entry view, so frames
  /// stop changing (and re-emitting image data) underneath it.
  animation_frozen_at: Option<Duration>,
  /// When the next animation frame is due, if an animated image was visible in
  /// the last render. The main loop redraws once this passes.
  pub(crate) next_animation_frame: Option<Instant>,
}

impl App {
  #[allow(clippy::too_many_arguments)]
  pub fn new(
    feeds: Vec<Feed>,
    general_config: GeneralConfig,
    ui_config: UiConfig,
    feed_config: Vec<FeedConfig>,
    query_config: Vec<QueryFeed>,
    feed_tx: mpsc::UnboundedSender<FeedUpdate>,
    cache: FeedCache,
    feeds_path: std::path::PathBuf,
    image_cache_dir: std::path::PathBuf,
    picker: Picker,
  ) -> Self {
    let display_feeds = Self::build_display_feeds(&feeds, &query_config);
    let hide_read = !ui_config.show_read_entries;
    let show_images = ui_config.show_images;
    let compact_mode = ui_config.compact_mode;
    let image_fetch_concurrency = ui_config.image_fetch_concurrency.max(1);
    let theme = Theme::from_config(&ui_config.theme);

    let tag_list = Self::build_tag_list(&feeds);
    let cached_feed_count = feeds.iter().filter(|f| !f.archived).count();
    let feed_errors = query_config
      .iter()
      .filter_map(|qf| {
        let error = query::parse_query(&qf.query).err()?;
        Some(FeedError {
          name: format!("Query \"{}\"", qf.name),
          error,
        })
      })
      .collect();

    Self {
      feeds,
      display_feeds,
      feed_config,
      query_config,
      feeds_path,
      feed_index: 0,
      feed_list_state: TableState::default().with_selected(Some(0)),
      entry_list_state: TableState::default(),
      state: AppState::BrowsingFeeds,
      list_pane: ListPane::Feeds,
      previous_list_pane: ListPane::Feeds,
      tag_list,
      tag_index: 0,
      tag_list_state: TableState::default().with_selected(Some(0)),
      entry_scroll: 0,
      entry_max_scroll: 0,
      general_config,
      ui_config,
      exit: false,
      feed_tx,
      loading_state: LoadingState::idle(cached_feed_count),
      current_feed: None,
      feed_errors,
      show_error_popup: false,
      error_scroll: 0,
      show_help_popup: false,
      help_scroll: 0,
      show_links_popup: false,
      links_scroll: 0,
      links_selected: 0,
      show_images_popup: false,
      images_scroll: 0,
      images_selected: 0,
      image_viewer: None,
      show_toc_popup: false,
      toc_scroll: 0,
      toc_selected: 0,
      show_confirm_popup: false,
      confirm_feed_name: String::new(),
      pending_delete: None,
      marked_entries: HashSet::new(),
      deleted_batches: Vec::new(),
      show_add_feed_popup: false,
      add_feed_form: AddFeedForm::default(),
      show_save_popup: false,
      save_entry_form: SaveEntryForm::default(),
      input: InputState {
        hide_read,
        ..InputState::default()
      },
      cache,
      theme,
      active_query: None,
      query_return_feed: 0,
      viewport_height: 0,
      visible_indices_cache: Vec::new(),
      dirty: true,
      picker,
      image_cache: HashMap::new(),
      image_disk_cache: DiskImageCache::new(image_cache_dir),
      image_pending: HashSet::new(),
      image_failed: HashSet::new(),
      image_errors: HashMap::new(),
      image_semaphore: Arc::new(Semaphore::new(image_fetch_concurrency)),
      entry_render_cache: entry_view::EntryRenderCache::default(),
      show_images,
      compact_mode,
      animation_epoch: Instant::now(),
      animation_frozen_at: None,
      next_animation_frame: None,
    }
  }

  /// Whether any popup that can be drawn over the entry view is open.
  /// (The loading and error popups only render in the feed list view.)
  pub(crate) fn entry_overlay_visible(&self) -> bool {
    self.show_help_popup
      || self.show_links_popup
      || self.show_images_popup
      || self.show_toc_popup
      || self.show_confirm_popup
      || self.pending_delete.is_some()
      || self.show_add_feed_popup
      || self.show_save_popup
  }

  pub fn should_exit(&self) -> bool {
    self.exit
  }

  /// Record an internal error so the user can see it in the TUI error popup.
  pub(crate) fn push_error(&mut self, name: impl Into<String>, error: impl Into<String>) {
    self.feed_errors.push(FeedError {
      name: name.into(),
      error: error.into(),
    });
  }

  pub fn handle_feed_update(&mut self, update: FeedUpdate) {
    self.dirty = true;
    match update {
      FeedUpdate::Replace(new_feeds) => {
        if self.loading_state.is_loading {
          for feed in new_feeds.iter() {
            self.loading_state.updated_feeds.push(feed.title.clone());
          }
        }
        for (i, feed) in new_feeds.iter().enumerate() {
          let interval = Self::feed_config_interval(&self.feed_config, &feed.url);
          if let Err(e) = self.cache.save_feed(feed, i, interval) {
            self.push_error(&feed.title, format!("Failed to cache: {}", e));
          }
        }
        drop(new_feeds);
        let anchor = self.view_anchor();
        self.feeds.clear();
        self.feeds = self.cache.load_all_feeds().unwrap_or_default();
        self.rebuild_display_feeds();
        self.restore_view(anchor);
      }

      FeedUpdate::FetchingFeed(name) => {
        self.current_feed = Some(name);
      }

      FeedUpdate::FeedError { name, error } => {
        self.feed_errors.push(FeedError { name, error });
      }

      FeedUpdate::UpdateSingle(feed) => {
        let (pos, interval) = self
          .feed_config
          .iter()
          .enumerate()
          .find(|(_, fc)| fc.link == feed.url)
          .map(|(pos, fc)| {
            (
              pos,
              fc.refresh
                .as_deref()
                .and_then(crate::config::parse_refresh_interval),
            )
          })
          .unwrap_or((0, None));
        if self.loading_state.is_loading {
          self.loading_state.updated_feeds.push(feed.title.clone());
        }
        if let Err(e) = self.cache.save_feed(&feed, pos, interval) {
          self.push_error(&feed.title, format!("Failed to cache: {}", e));
        }
        let anchor = self.view_anchor();
        // Reload only the updated feed from cache to pick up merged entries
        // (old entries preserved by the cache upsert), then replace in-place.
        if let Ok(Some(updated_feed)) = self.cache.load_feed_by_url(&feed.url) {
          if let Some(existing_pos) = self.feeds.iter().position(|f| f.url == updated_feed.url) {
            self.feeds[existing_pos] = updated_feed;
          } else {
            self.feeds = self.cache.load_all_feeds().unwrap_or_default();
          }
        } else {
          self.feeds = self.cache.load_all_feeds().unwrap_or_default();
        }
        self.rebuild_display_feeds();
        self.restore_view(anchor);
      }

      FeedUpdate::SkippedFeed(name) => {
        if self.loading_state.is_loading {
          self.loading_state.skipped_feeds.push(name);
        }
      }

      FeedUpdate::FetchComplete => {
        let anchor = self.view_anchor();
        self.feeds.clear();
        self.feeds = self.cache.load_all_feeds().unwrap_or_default();
        self.rebuild_display_feeds();
        self.restore_view(anchor);
        if self.loading_state.is_loading {
          self.loading_state.stop();
        }
        self.current_feed = None;
      }

      FeedUpdate::ImageReady { url, image } => {
        self.image_pending.remove(&url);
        self.image_cache.insert(url, image);
      }

      FeedUpdate::ViewerRaster { request, image } => {
        self.handle_viewer_raster(request, image);
      }

      FeedUpdate::ImageError { url, error } => {
        self.image_pending.remove(&url);
        self.image_errors.insert(url.clone(), error.clone());
        // Report each failing image once; slow or flaky links are normal and
        // should not re-trigger the error popup on every scroll.
        if self.image_failed.insert(url.clone()) {
          // Inline data: URLs can be many kilobytes; show only their start.
          let shown = if url.starts_with("data:") && url.chars().count() > 60 {
            format!("{}…", url.chars().take(60).collect::<String>())
          } else {
            url
          };
          self.push_error("Image", format!("{}: {}", shown, error));
        }
      }
    }
  }

  pub fn refresh_feeds(&mut self) {
    if self.loading_state.is_loading {
      return;
    }

    self.loading_state.start();
    self.feed_errors.clear();
    self.show_error_popup = false;
    let feeds = self.feed_config.clone();
    let tx = self.feed_tx.clone();

    tokio::spawn(async move {
      feeds::fetch_feed_with_progress(feeds, tx).await;
    });
  }

  pub fn refresh_selected_feed(&mut self) {
    if self.loading_state.is_loading {
      return;
    }

    let selected = self.feed_list_state.selected().unwrap_or(0);

    let feeds_to_refresh: Vec<FeedConfig> = match self.display_feeds.get(selected) {
      Some(DisplayFeed::Regular(i)) => {
        // Single feed — find its config by URL
        self
          .feeds
          .get(*i)
          .and_then(|f| self.feed_config.iter().find(|fc| fc.link == f.url))
          .cloned()
          .map(|fc| vec![fc])
          .unwrap_or_default()
      }

      Some(DisplayFeed::Query { .. }) => self
        .query_at(selected)
        .and_then(|q| query::parse_query(q).ok())
        .map(|query| {
          self
            .feed_config
            .iter()
            .filter(|fc| query::config_feed_matches(fc, &query))
            .cloned()
            .collect()
        })
        .unwrap_or_default(),

      None => vec![],
    };

    if feeds_to_refresh.is_empty() {
      return;
    }

    self.loading_state.start();
    self.feed_errors.clear();
    self.show_error_popup = false;

    let tx = self.feed_tx.clone();
    tokio::spawn(async move {
      feeds::fetch_feeds_subset_with_progress(feeds_to_refresh, tx).await;
    });
  }

  /// Look up the refresh interval for a feed URL from the feed config.
  fn feed_config_interval(feed_config: &[FeedConfig], url: &str) -> Option<u64> {
    feed_config
      .iter()
      .find(|fc| fc.link == url)
      .and_then(|fc| fc.refresh.as_deref())
      .and_then(crate::config::parse_refresh_interval)
  }

  pub fn render(&mut self, frame: &mut Frame) {
    let area = frame.area();
    // Minus the borders, header and spacing around the content.
    self.viewport_height = area.height.saturating_sub(4);
    self.next_animation_frame = None;

    match self.state {
      AppState::ViewingEntry => {
        // `rendered` distinguishes "the entry was drawn and max_scroll==0
        // because it's short" from "nothing was drawn this frame" (e.g. a
        // stale index after a background refresh) — only the former should
        // ever trigger bottom-detection's mark-as-read.
        if self.image_viewer.is_some() {
          self.render_image_viewer(frame, area);
          return;
        }
        let mut max_scroll = 0usize;
        let mut rendered = false;
        let overlay = self.entry_overlay_visible();
        let now = self.animation_epoch.elapsed();
        let animation_elapsed = if overlay {
          *self.animation_frozen_at.get_or_insert(now)
        } else {
          self.animation_frozen_at = None;
          now
        };
        if let Some(real_idx) = self.input.current_entry_relative_index {
          if let Some(display_feed) = self.display_feeds.get(self.feed_index) {
            if let Some(entry) = display_feed.entries(&self.feeds).get(real_idx) {
              max_scroll = entry_view::render(
                frame,
                area,
                display_feed.title(&self.feeds),
                entry,
                &mut self.entry_scroll,
                &mut entry_view::EntryViewConfig {
                  show_borders: self.ui_config.show_borders,
                  show_scrollbar: self.ui_config.show_scrollbar,
                  horizontal_padding: self.ui_config.entry_padding,
                  max_width: self.ui_config.entry_max_width,
                  theme: &self.theme,
                  picker: &self.picker,
                  image_cache: &self.image_cache,
                  image_pending: &self.image_pending,
                  render_cache: &mut self.entry_render_cache,
                  show_images: self.show_images,
                  animate_images: self.ui_config.animate_images,
                  animation_elapsed,
                },
              );
              rendered = true;
              if !overlay {
                self.next_animation_frame = self
                  .entry_render_cache
                  .next_frame_in()
                  .map(|wait| Instant::now() + wait);
              }
            }
          }
        }
        self.entry_max_scroll = max_scroll;
        if rendered && self.entry_scroll >= max_scroll {
          self.mark_open_entry_read();
        }
      }
      _ => {
        let hide_read = self.hides_read();
        feeds_list_view::render(
          frame,
          area,
          &mut feeds_list_view::FeedsViewState {
            raw_feeds: &self.feeds,
            display_feeds: &self.display_feeds,
            feed_state: &mut self.feed_list_state,
            entry_state: &mut self.entry_list_state,
            app_state: self.state,
            list_pane: self.list_pane,
            tag_list: &self.tag_list,
            tag_state: &mut self.tag_list_state,
            show_borders: self.ui_config.show_borders,
            show_scrollbar: self.ui_config.show_scrollbar,
            loading_state: &self.loading_state,
            current_feed: self.current_feed.as_deref(),
            feed_errors: &self.feed_errors,
            show_error_popup: self.show_error_popup,
            error_scroll: &mut self.error_scroll,
            hide_read,
            compact_mode: self.compact_mode,
            search_active: self.input.search_active,
            search_query: &self.input.search_query,
            search_cursor: self.input.search_query.cursor,
            search_matches: &self.input.search_matches,
            search_match_cursor: self.input.search_match_cursor,
            query_prompt: self.input.query_active.then_some(&self.input),
            marked_entries: &self.marked_entries,
            theme: &self.theme,
          },
        );
      }
    }

    if self.show_help_popup {
      help_view::render_help_popup(
        frame,
        area,
        &mut self.help_scroll,
        help_view::HelpSearch {
          query: &self.input.help_search,
          active: self.input.help_search_active,
        },
        self.ui_config.show_scrollbar,
        &self.theme,
      );
    }

    if self.show_links_popup {
      if let Some(real_idx) = self.input.current_entry_relative_index {
        if let Some(display_feed) = self.display_feeds.get(self.feed_index) {
          if let Some(entry) = display_feed.entries(&self.feeds).get(real_idx) {
            links_view::render_links_popup(
              frame,
              area,
              &entry.links,
              &mut self.links_selected,
              &mut self.links_scroll,
              self.ui_config.show_scrollbar,
              &self.theme,
            );
          }
        }
      }
    }

    if self.show_images_popup {
      let items = self.image_list_items();
      images_view::render_images_popup(
        frame,
        area,
        &items,
        &mut self.images_selected,
        &mut self.images_scroll,
        self.ui_config.show_scrollbar,
        &self.theme,
      );
    }

    if self.show_toc_popup {
      toc_view::render_toc_popup(
        frame,
        area,
        self.entry_render_cache.headings(),
        self.entry_render_cache.current_heading(),
        &mut self.toc_selected,
        &mut self.toc_scroll,
        self.ui_config.show_scrollbar,
        &self.theme,
      );
    }

    if self.show_confirm_popup {
      let message = format!(
        "Mark all entries in \"{}\" as read?",
        self.confirm_feed_name
      );
      feeds_list_view::render_confirm_popup(frame, area, &message, &self.theme);
    }

    if let Some(pending) = &self.pending_delete {
      feeds_list_view::render_confirm_popup(frame, area, &pending.message, &self.theme);
    }

    if self.show_add_feed_popup {
      feeds_list_view::render_add_feed_popup(frame, area, &mut self.add_feed_form, &self.theme);
    }

    if self.show_save_popup {
      feeds_list_view::render_save_popup(frame, area, &mut self.save_entry_form, &self.theme);
    }
  }

  pub fn handle_key(&mut self, key: KeyEvent) {
    self.dirty = true;
    // The viewer covers the whole screen, so it takes every key.
    if self.image_viewer.is_some() {
      self.handle_image_viewer_key(key);
      return;
    }
    if self.show_help_popup && self.input.help_search_active {
      self.handle_help_search_key(key);
      return;
    }

    // Movement keys scroll the help; any other key only closes it.
    if self.show_help_popup {
      let half_page = usize::from(self.viewport_height / 2).max(1);
      let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
      match key.code {
        KeyCode::Down | KeyCode::Char('j') => {
          self.help_scroll = self.help_scroll.saturating_add(1);
        }
        KeyCode::Up | KeyCode::Char('k') => {
          self.help_scroll = self.help_scroll.saturating_sub(1);
        }
        KeyCode::PageDown => self.help_scroll = self.help_scroll.saturating_add(half_page),
        KeyCode::PageUp => self.help_scroll = self.help_scroll.saturating_sub(half_page),
        KeyCode::Char('d') if ctrl => {
          self.help_scroll = self.help_scroll.saturating_add(half_page);
        }
        KeyCode::Char('u') if ctrl => {
          self.help_scroll = self.help_scroll.saturating_sub(half_page);
        }
        KeyCode::Home | KeyCode::Char('g') => self.help_scroll = 0,
        KeyCode::End | KeyCode::Char('G') => self.help_scroll = usize::MAX,
        KeyCode::Char('/') => self.input.help_search_active = true,
        _ => {
          self.show_help_popup = false;
          self.help_scroll = 0;
          self.input.help_search.clear();
        }
      }
      return;
    }

    if self.show_error_popup {
      match key.code {
        KeyCode::Esc | KeyCode::Char('e') | KeyCode::Char('E') | KeyCode::Enter => {
          self.show_error_popup = false;
          self.error_scroll = 0;
          return;
        }
        KeyCode::Char('d') | KeyCode::Char('D') => {
          self.feed_errors.clear();
          self.show_error_popup = false;
          self.error_scroll = 0;
          return;
        }
        KeyCode::Down | KeyCode::Char('j') => {
          self.error_scroll = self.error_scroll.saturating_add(1);
          return;
        }
        KeyCode::Up | KeyCode::Char('k') => {
          self.error_scroll = self.error_scroll.saturating_sub(1);
          return;
        }
        KeyCode::Home | KeyCode::Char('g') => {
          self.error_scroll = 0;
          return;
        }
        KeyCode::End | KeyCode::Char('G') => {
          self.error_scroll = usize::MAX;
          return;
        }
        _ => return,
      }
    }

    if self.show_links_popup {
      match key.code {
        KeyCode::Esc | KeyCode::Char('L') => {
          self.show_links_popup = false;
          self.links_scroll = 0;
          self.links_selected = 0;
          return;
        }
        KeyCode::Down | KeyCode::Char('j') => {
          self.links_selected = self.links_selected.saturating_add(1);
          // Clamping happens in the render function
          return;
        }
        KeyCode::Up | KeyCode::Char('k') => {
          self.links_selected = self.links_selected.saturating_sub(1);
          return;
        }
        KeyCode::Home | KeyCode::Char('g') => {
          self.links_selected = 0;
          self.links_scroll = 0;
          return;
        }
        KeyCode::End | KeyCode::Char('G') => {
          self.links_selected = usize::MAX;
          return;
        }
        KeyCode::Enter | KeyCode::Char('o') | KeyCode::Char('O') => {
          self.open_selected_link();
          return;
        }
        KeyCode::Char('y') => {
          self.yank_selected_link();
          return;
        }
        _ => return,
      }
    }

    if self.show_images_popup {
      self.handle_images_popup_key(key);
      return;
    }

    if self.show_toc_popup {
      match key.code {
        KeyCode::Esc | KeyCode::Char('t') => {
          self.show_toc_popup = false;
          self.toc_scroll = 0;
          return;
        }
        KeyCode::Down | KeyCode::Char('j') => {
          self.toc_selected = self.toc_selected.saturating_add(1);
          return;
        }
        KeyCode::Up | KeyCode::Char('k') => {
          self.toc_selected = self.toc_selected.saturating_sub(1);
          return;
        }
        KeyCode::Home | KeyCode::Char('g') => {
          self.toc_selected = 0;
          self.toc_scroll = 0;
          return;
        }
        KeyCode::End | KeyCode::Char('G') => {
          self.toc_selected = usize::MAX;
          return;
        }
        KeyCode::Enter => {
          self.jump_to_toc_selection();
          self.show_toc_popup = false;
          self.toc_scroll = 0;
          return;
        }
        _ => return,
      }
    }

    if self.show_confirm_popup {
      match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => {
          self.show_confirm_popup = false;
          self.mark_current_feed_read();
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
          self.show_confirm_popup = false;
          self.confirm_feed_name.clear();
        }
        _ => {} // ignore all other keys while popup is open
      }
      return;
    }

    if self.pending_delete.is_some() {
      match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => {
          if let Some(pending) = self.pending_delete.take() {
            self.delete_entries(pending.keys);
          }
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => self.pending_delete = None,
        _ => {} // ignore all other keys while popup is open
      }
      return;
    }

    if self.show_add_feed_popup {
      self.handle_add_feed_key(key);
      return;
    }

    if self.show_save_popup {
      self.handle_save_entry_key(key);
      return;
    }

    // ── Fuzzy search input mode ──────────────────────────────────────────
    if self.input.search_active {
      match key.code {
        KeyCode::Esc => {
          // Cancel search — clear query and restore original position
          self.input.clear_search();
        }
        KeyCode::Enter => {
          // Confirm search — keep current selection, close search bar
          self.input.clear_search();
        }
        KeyCode::Backspace => {
          self.input.search_query.backspace();
          self.update_search_matches();
        }
        KeyCode::Left => {
          self.input.search_query.move_left();
        }
        KeyCode::Right => {
          self.input.search_query.move_right();
        }
        KeyCode::Home => {
          self.input.search_query.move_home();
        }
        KeyCode::End => {
          self.input.search_query.move_end();
        }
        // Next match: Ctrl+n or Tab
        KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
          self.search_next_match();
        }
        KeyCode::Tab => {
          self.search_next_match();
        }
        // Previous match: Ctrl+p or Shift+Tab
        KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
          self.search_prev_match();
        }
        KeyCode::BackTab => {
          self.search_prev_match();
        }
        KeyCode::Char(c) => {
          self.input.search_query.insert_char(c);
          self.update_search_matches();
        }
        _ => {} // ignore other keys while searching
      }
      return;
    }

    if self.input.query_active {
      self.handle_query_key(key);
      return;
    }

    // Ctrl chords come first: the plain arms below ignore modifiers.
    if key.modifiers.contains(KeyModifiers::CONTROL) {
      let handled = match key.code {
        KeyCode::Char('d') => {
          self.handle_half_page(true);
          true
        }
        KeyCode::Char('u') => {
          self.handle_half_page(false);
          true
        }
        KeyCode::Char('z') => {
          if self.state != AppState::ViewingEntry {
            self.undo_delete();
          }
          true
        }
        _ => false,
      };
      if handled {
        self.input.cancel_sequence();
        return;
      }
    }

    match key.code {
      KeyCode::Char('q') | KeyCode::Char('Q') => {
        if self.state == AppState::ViewingEntry {
          self.persist_current_entry_scroll();
        }
        self.exit = true;
      }
      KeyCode::Char('?') => {
        self.show_help_popup = !self.show_help_popup;
        self.help_scroll = 0;
      }
      KeyCode::Char('r') => self.refresh_selected_feed(),
      KeyCode::Char('R') => self.refresh_feeds(),
      KeyCode::Char('e') => {
        if !self.feed_errors.is_empty() {
          self.show_error_popup = !self.show_error_popup;
        }
      }
      KeyCode::Char('u') | KeyCode::Char('U') => {
        self.input.cancel_sequence();
        self.marked_entries.clear();
        self.input.hide_read = !self.input.hide_read;
        self.invalidate_visible_indices();
        // Reset selection so it doesn't point out-of-bounds in the filtered list
        if !self.visible_entry_indices().is_empty() {
          self.entry_list_state.select(Some(0));
        }
      }
      KeyCode::Char('i') | KeyCode::Char('I') => {
        self.show_images = !self.show_images;
        if self.show_images && self.state == AppState::ViewingEntry {
          self.queue_entry_images();
        }
      }
      KeyCode::Char('c') | KeyCode::Char('C') => {
        self.compact_mode = !self.compact_mode;
      }
      KeyCode::Char('m') | KeyCode::Char('M') => self.toggle_read(),
      KeyCode::Char('f') => self.toggle_starred(),
      KeyCode::Char('F') => {
        if self.state == AppState::BrowsingFeeds {
          self.input.cancel_sequence();
          self.open_query(display::FAVOURITES_QUERY.to_string());
        }
      }
      KeyCode::Char(' ') => {
        if self.state == AppState::BrowsingEntries {
          self.input.cancel_sequence();
          self.toggle_mark();
        }
      }
      KeyCode::Char('V') => {
        if self.state == AppState::BrowsingEntries {
          self.toggle_mark_all();
        }
      }
      KeyCode::Esc => {
        self.input.cancel_sequence();
        if self.state == AppState::BrowsingEntries {
          self.marked_entries.clear();
        }
      }
      KeyCode::Char('A') => match self.state {
        AppState::BrowsingFeeds | AppState::BrowsingEntries | AppState::ViewingEntry => {
          self.request_mark_feed_read();
        }
        #[allow(unreachable_patterns)]
        _ => {}
      },
      KeyCode::Char('D') => self.request_delete(),
      KeyCode::Char('o') | KeyCode::Char('O') => match self.state {
        AppState::BrowsingEntries | AppState::ViewingEntry => {
          self.open_current_entry_in_browser();
        }
        _ => {}
      },
      KeyCode::Char('p') | KeyCode::Char('P') => match self.state {
        AppState::BrowsingEntries | AppState::ViewingEntry => {
          self.open_media_in_player();
        }
        _ => {}
      },
      KeyCode::Char('L') => {
        if self.state == AppState::ViewingEntry {
          self.show_links_popup = !self.show_links_popup;
          self.links_scroll = 0;
          self.links_selected = 0;
        }
      }
      KeyCode::Char('z') => self.open_image_viewer(None),
      KeyCode::Char('Z') => {
        if self.state == AppState::ViewingEntry {
          self.show_images_popup = !self.show_images_popup;
          self.images_scroll = 0;
          self.images_selected = 0;
        }
      }
      KeyCode::Char('s') | KeyCode::Char('S') => {
        if self.state == AppState::ViewingEntry {
          self.open_save_popup();
        } else if key.code == KeyCode::Char('s') {
          self.input.cancel_sequence();
          self.open_query_prompt();
        }
      }
      KeyCode::Char('y') => match self.state {
        AppState::BrowsingEntries | AppState::ViewingEntry => {
          self.yank_entry_link();
        }
        _ => {}
      },
      KeyCode::Char('t') | KeyCode::Char('T') => match self.state {
        AppState::BrowsingFeeds => {
          self.input.cancel_sequence();
          self.list_pane = match self.list_pane {
            ListPane::Feeds => ListPane::Tags,
            ListPane::Tags => ListPane::Feeds,
          };
          self.tag_list_state.select(Some(0));
          self.tag_index = 0;
        }
        AppState::ViewingEntry if self.entry_render_cache.headings().len() > 1 => {
          self.show_toc_popup = !self.show_toc_popup;
          self.toc_scroll = 0;
          self.toc_selected = self.entry_render_cache.current_heading().unwrap_or(0);
        }
        _ => {}
      },
      KeyCode::Char('a') => {
        if self.state == AppState::BrowsingFeeds {
          self.input.cancel_sequence();
          self.add_feed_form.clear();
          self.show_add_feed_popup = true;
        }
      }
      KeyCode::Char('E') => {
        if self.state == AppState::BrowsingFeeds {
          self.input.cancel_sequence();
          self.open_edit_feed_popup();
        }
      }
      KeyCode::Char('/') => match self.state {
        AppState::BrowsingFeeds | AppState::BrowsingEntries => {
          self.input.cancel_sequence();
          self.input.search_active = true;
          self.input.search_query.clear();
          self.input.search_matches.clear();
          self.input.search_match_cursor = 0;
        }
        _ => {}
      },
      KeyCode::Up | KeyCode::Char('k') => {
        self.input.cancel_sequence();
        self.handle_up();
      }
      KeyCode::Down | KeyCode::Char('j') => {
        self.input.cancel_sequence();
        self.handle_down();
      }
      KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter => {
        self.input.cancel_sequence();
        self.handle_enter();
      }
      KeyCode::Left | KeyCode::Char('h') | KeyCode::Backspace => {
        self.input.cancel_sequence();
        self.handle_back();
      }
      KeyCode::PageDown => {
        self.input.cancel_sequence();
        self.handle_half_page(true);
      }
      KeyCode::PageUp => {
        self.input.cancel_sequence();
        self.handle_half_page(false);
      }
      KeyCode::Char('J') | KeyCode::Char('K') => {
        self.input.cancel_sequence();
        if self.state == AppState::ViewingEntry {
          self.step_entry(key.code == KeyCode::Char('J'));
        }
      }
      KeyCode::Home => {
        self.input.cancel_sequence();
        self.handle_go_top();
      }
      KeyCode::End => {
        self.input.cancel_sequence();
        self.handle_go_bottom();
      }
      KeyCode::Char('G') => {
        self.input.cancel_sequence();
        self.handle_go_bottom();
      }
      KeyCode::Char('g') => {
        if self.input.vim_g {
          self.input.vim_g = false;
          self.handle_go_top();
        } else {
          self.input.vim_g = true;
        }
      }
      _ => {
        self.input.cancel_sequence();
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::feeds::FeedEntry;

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

  fn test_picker() -> Picker {
    Picker::halfblocks()
  }

  /// Fresh scratch directory for `feeds_path`/`image_cache_dir` in tests, so
  /// `App::new` never resolves to the real `~/.config/shinbun`. A new dir per
  /// call keeps concurrently-run tests from racing on the same file; the
  /// `TempDir` guard is intentionally leaked so the path stays valid for the
  /// life of the `App` under test.
  fn test_scratch_dir() -> std::path::PathBuf {
    tempfile::tempdir().unwrap().keep()
  }

  fn make_test_app() -> App {
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    let scratch = test_scratch_dir();
    App::new(
      vec![],
      GeneralConfig::default(),
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    )
  }

  fn make_app_with_feeds(feeds: Vec<Feed>) -> App {
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    let scratch = test_scratch_dir();
    App::new(
      feeds,
      GeneralConfig::default(),
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    )
  }

  #[test]
  fn test_app_initial_state() {
    let app = make_test_app();
    assert_eq!(app.state, AppState::BrowsingFeeds);
    assert!(!app.exit);
    assert!(!app.show_help_popup);
    assert!(!app.show_error_popup);
  }

  #[test]
  fn test_app_quit() {
    let mut app = make_test_app();
    assert!(!app.should_exit());
    app.handle_key(KeyEvent::from(KeyCode::Char('q')));
    assert!(app.should_exit());
  }

  #[test]
  fn test_app_toggle_help() {
    let mut app = make_test_app();
    assert!(!app.show_help_popup);
    app.handle_key(KeyEvent::from(KeyCode::Char('?')));
    assert!(app.show_help_popup);
    app.handle_key(KeyEvent::from(KeyCode::Char('?')));
    assert!(!app.show_help_popup);
  }

  #[test]
  fn test_app_help_popup_scroll() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('?')));
    assert!(app.show_help_popup);

    // Scroll down
    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    assert_eq!(app.help_scroll, 1);

    // Scroll up
    app.handle_key(KeyEvent::from(KeyCode::Char('k')));
    assert_eq!(app.help_scroll, 0);

    // Can't scroll past 0
    app.handle_key(KeyEvent::from(KeyCode::Char('k')));
    assert_eq!(app.help_scroll, 0);

    // Close with Esc resets scroll
    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    app.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(!app.show_help_popup);
    assert_eq!(app.help_scroll, 0);
  }

  #[test]
  fn test_app_help_popup_other_keys_only_close_it() {
    let mut app = make_test_app();
    for c in ['q', 'u', 'a'] {
      app.handle_key(KeyEvent::from(KeyCode::Char('?')));
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
      assert!(!app.show_help_popup);
    }
    // None of them did what they normally do.
    assert!(!app.should_exit());
    assert!(!app.input.hide_read);
    assert!(!app.show_add_feed_popup);
  }

  #[test]
  fn test_app_help_search() {
    let mut app = make_test_app();
    press(&mut app, "?jj/favourite");
    // Typed letters neither scroll nor close, and results start at the top.
    assert!(app.show_help_popup);
    assert_eq!(app.help_scroll, 0);
    let screen = draw(&mut app);
    assert!(screen.contains("toggle favourite") && !screen.contains("fuzzy search"));

    // Enter keeps the filter and returns to scrolling; `/` resumes editing.
    press(&mut app, "\n");
    assert!(app.show_help_popup && !app.input.help_search_active);
    assert!(!draw(&mut app).contains("fuzzy search"));
    press(&mut app, "/\x08");
    assert_eq!(app.input.help_search, "favourit");

    // Esc drops the search but not the popup, which the next key closes.
    press(&mut app, "\x1b");
    assert!(app.show_help_popup);
    assert!(app.input.help_search.is_empty());
    press(&mut app, "\x1b");
    assert!(!app.show_help_popup);

    // Closing with a filter in place forgets it.
    press(&mut app, "?/x\nq?");
    assert!(app.show_help_popup && app.input.help_search.is_empty());
  }

  #[test]
  fn test_app_help_popup_half_page_scroll() {
    let mut app = make_test_app();
    app.viewport_height = 20;
    app.handle_key(KeyEvent::from(KeyCode::Char('?')));
    press_ctrl(&mut app, 'd');
    app.handle_key(KeyEvent::from(KeyCode::PageDown));
    assert_eq!(app.help_scroll, 20);
    press_ctrl(&mut app, 'u');
    app.handle_key(KeyEvent::from(KeyCode::PageUp));
    assert_eq!(app.help_scroll, 0);
    assert!(app.show_help_popup);
  }

  #[test]
  fn test_app_navigation_feeds() {
    let feeds = vec![
      make_feed("http://a.com", "A", vec![]),
      make_feed("http://b.com", "B", vec![]),
      make_feed("http://c.com", "C", vec![]),
    ];
    let mut app = make_app_with_feeds(feeds);
    assert_eq!(app.feed_index, 0);

    // Move down
    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    assert_eq!(app.feed_index, 1);

    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    assert_eq!(app.feed_index, 2);

    // Can't go past last
    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    assert_eq!(app.feed_index, 2);

    // Move up
    app.handle_key(KeyEvent::from(KeyCode::Char('k')));
    assert_eq!(app.feed_index, 1);

    // Go to bottom with G
    app.handle_key(KeyEvent::from(KeyCode::Char('G')));
    assert_eq!(app.feed_index, 2);

    // Go to top with gg
    app.handle_key(KeyEvent::from(KeyCode::Char('g')));
    app.handle_key(KeyEvent::from(KeyCode::Char('g')));
    assert_eq!(app.feed_index, 0);
  }

  #[test]
  fn test_app_enter_entries_and_back() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    // Enter entries
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.state, AppState::BrowsingEntries);

    // Go back to feeds
    app.handle_key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.state, AppState::BrowsingFeeds);
  }

  #[test]
  fn test_app_enter_entry_view() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    // Navigate to entries
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.state, AppState::BrowsingEntries);

    // Open entry
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.state, AppState::ViewingEntry);
    assert_eq!(app.input.current_entry_relative_index, Some(0));

    // Go back
    app.handle_key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.state, AppState::BrowsingEntries);
    assert!(app.input.current_entry_relative_index.is_none());
  }

  #[test]
  fn test_app_opening_entry_no_longer_marks_it_read() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // ViewingEntry
    assert_eq!(app.state, AppState::ViewingEntry);
    assert!(!app.feeds[0].entries[0].read);
  }

  /// App viewing an entry with two images, both already decoded (so no
  /// fetch is spawned), rendered once so the entry's image list is known.
  fn app_viewing_entry_with_images() -> (App, ratatui::Terminal<ratatui::backend::TestBackend>) {
    use crate::image_cache::DecodedImage;
    let mut entry = make_entry("Post 1", None, false);
    entry.text = "intro\n\n![diagram](https://e.com/a.svg)\n\n![](https://e.com/b.png)".into();
    let mut app = make_app_with_feeds(vec![make_feed("http://a.com", "Feed A", vec![entry])]);
    for url in ["https://e.com/a.svg", "https://e.com/b.png"] {
      app.image_cache.insert(
        url.to_string(),
        DecodedImage::Still(image::DynamicImage::new_rgba8(40, 20)),
      );
    }
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.state, AppState::ViewingEntry);
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    (app, terminal)
  }

  #[test]
  fn test_image_viewer_open_cycle_and_close() {
    let (mut app, mut terminal) = app_viewing_entry_with_images();
    app.handle_key(KeyEvent::from(KeyCode::Char('z')));
    assert_eq!(app.image_viewer.as_ref().map(|v| v.index), Some(0));
    terminal.draw(|f| app.render(f)).unwrap();
    let screen: String = terminal
      .backend()
      .buffer()
      .content
      .iter()
      .map(|c| c.symbol())
      .collect();
    assert!(screen.contains("Image 1/2"), "{screen}");

    app.handle_key(KeyEvent::from(KeyCode::Char('n')));
    assert_eq!(app.image_viewer.as_ref().map(|v| v.index), Some(1));
    app.handle_key(KeyEvent::from(KeyCode::Char('n')));
    assert_eq!(app.image_viewer.as_ref().map(|v| v.index), Some(0));
    app.handle_key(KeyEvent::from(KeyCode::Char('+')));
    assert_eq!(app.image_viewer.as_ref().map(|v| v.zoom()), Some(1.5));
    terminal.draw(|f| app.render(f)).unwrap();

    // `q` closes the viewer instead of quitting.
    app.handle_key(KeyEvent::from(KeyCode::Char('q')));
    assert!(app.image_viewer.is_none());
    assert!(!app.should_exit());
    assert_eq!(app.state, AppState::ViewingEntry);
  }

  #[test]
  fn test_images_popup_lists_and_opens_viewer() {
    let (mut app, mut terminal) = app_viewing_entry_with_images();
    app.handle_key(KeyEvent::from(KeyCode::Char('Z')));
    assert!(app.show_images_popup);
    let items = app.image_list_items();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].label, "diagram");
    assert_eq!(items[1].label, "b.png");
    assert_eq!(items[1].status, "40x20");
    terminal.draw(|f| app.render(f)).unwrap();

    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    app.handle_key(KeyEvent::from(KeyCode::Char('z')));
    assert!(!app.show_images_popup);
    assert_eq!(app.image_viewer.as_ref().map(|v| v.index), Some(1));

    app.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(app.image_viewer.is_none());
    app.handle_key(KeyEvent::from(KeyCode::Char('Z')));
    app.handle_key(KeyEvent::from(KeyCode::Char('Z')));
    assert!(!app.show_images_popup);
  }

  #[test]
  fn test_leaving_entry_closes_image_viewer() {
    let (mut app, _terminal) = app_viewing_entry_with_images();
    app.handle_key(KeyEvent::from(KeyCode::Char('z')));
    assert!(app.image_viewer.is_some());
    app.image_viewer = None;
    app.handle_key(KeyEvent::from(KeyCode::Char('Z')));
    app.handle_key(KeyEvent::from(KeyCode::Esc));
    app.open_image_viewer(Some(1));
    app.handle_back();
    assert!(app.image_viewer.is_none());
    assert!(!app.show_images_popup);
    assert_eq!(app.state, AppState::BrowsingEntries);
  }

  #[test]
  fn test_app_reaching_bottom_of_entry_marks_it_read() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut long_entry = make_entry("Post 1", None, false);
    // Enough paragraphs to exceed a 24-row viewport many times over, so the
    // entry starts far from its bottom.
    long_entry.text = (0..80)
      .map(|i| format!("Paragraph {i} with enough words to wrap across lines.\n"))
      .collect();
    let feeds = vec![make_feed("http://a.com", "Feed A", vec![long_entry])];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // ViewingEntry
    assert!(!app.feeds[0].entries[0].read);

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();

    // Content is much taller than the viewport, so scrolled to the top
    // should leave it unread and report a non-trivial max_scroll.
    assert!(app.entry_max_scroll > 0);
    assert!(!app.feeds[0].entries[0].read);

    // Jump to the bottom and render again — should now be marked read.
    app.entry_scroll = app.entry_max_scroll;
    terminal.draw(|frame| app.render(frame)).unwrap();
    assert!(app.feeds[0].entries[0].read);
  }

  #[test]
  fn test_app_short_entry_marked_read_on_first_render() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // ViewingEntry
    assert!(!app.feeds[0].entries[0].read);

    // A short, empty-text entry is fully visible the instant it's rendered,
    // so the very first render should detect scroll >= max_scroll.
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();

    assert!(app.feeds[0].entries[0].read);
  }

  #[test]
  fn test_app_marking_unread_resets_progress_and_does_not_reread() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut long_entry = make_entry("Post 1", None, false);
    long_entry.text = (0..80)
      .map(|i| format!("Paragraph {i} with enough words to wrap across lines.\n"))
      .collect();
    let feeds = vec![make_feed("http://a.com", "Feed A", vec![long_entry])];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // ViewingEntry

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    app.entry_scroll = app.entry_max_scroll;
    terminal.draw(|frame| app.render(frame)).unwrap();
    assert!(app.feeds[0].entries[0].read);

    // Manually mark it unread while still sitting at the bottom.
    app.handle_key(KeyEvent::from(KeyCode::Char('m')));
    assert!(!app.feeds[0].entries[0].read);
    assert_eq!(app.entry_scroll, 0);
    assert_eq!(app.feeds[0].entries[0].scroll_position, 0);

    // The next render must not immediately re-mark it read.
    terminal.draw(|frame| app.render(frame)).unwrap();
    assert!(!app.feeds[0].entries[0].read);
  }

  #[test]
  fn test_app_resumes_scroll_position_on_reopen() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // ViewingEntry
    app.entry_scroll = 5;
    app.entry_max_scroll = 10;

    // Leaving persists the scroll position onto the in-memory entry.
    app.handle_key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.feeds[0].entries[0].scroll_position, 5);

    // Reopening resumes from it instead of resetting to 0.
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.entry_scroll, 5);
  }

  #[test]
  fn test_app_back_after_bottom_read_clamps_selection_when_hiding_read() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);
    app.input.hide_read = true;

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // ViewingEntry

    // Short entry is fully visible on first render, so it's marked read
    // while still sitting in ViewingEntry — this is the new path that
    // didn't previously run before returning to a hide_read list.
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    assert!(app.feeds[0].entries[0].read);

    // Leaving must not panic or leave a selection pointing past an
    // now-empty (all-read, hidden) visible list.
    app.handle_key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.state, AppState::BrowsingEntries);
    assert!(app.visible_entry_indices().is_empty());
    assert_eq!(app.entry_list_state.selected(), None);
  }

  #[test]
  fn test_app_toggle_hide_read() {
    let mut app = make_test_app();
    assert!(!app.input.hide_read);
    app.handle_key(KeyEvent::from(KeyCode::Char('u')));
    assert!(app.input.hide_read);
    app.handle_key(KeyEvent::from(KeyCode::Char('u')));
    assert!(!app.input.hide_read);
  }

  #[test]
  fn test_app_toggle_compact_mode() {
    let mut app = make_test_app();
    assert!(!app.compact_mode);
    app.handle_key(KeyEvent::from(KeyCode::Char('c')));
    assert!(app.compact_mode);
    app.handle_key(KeyEvent::from(KeyCode::Char('c')));
    assert!(!app.compact_mode);
  }

  #[test]
  fn test_app_error_popup_toggle() {
    let mut app = make_test_app();
    // No errors → 'e' does nothing
    app.handle_key(KeyEvent::from(KeyCode::Char('e')));
    assert!(!app.show_error_popup);

    // Add an error and try again
    app.feed_errors.push(FeedError {
      name: "Test".to_string(),
      error: "error".to_string(),
    });
    app.handle_key(KeyEvent::from(KeyCode::Char('e')));
    assert!(app.show_error_popup);

    // Close with 'e'
    app.handle_key(KeyEvent::from(KeyCode::Char('e')));
    assert!(!app.show_error_popup);
  }

  #[test]
  fn test_app_error_popup_scroll() {
    let mut app = make_test_app();
    app.feed_errors.push(FeedError {
      name: "Test".to_string(),
      error: "error".to_string(),
    });
    app.handle_key(KeyEvent::from(KeyCode::Char('e')));
    assert!(app.show_error_popup);

    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    assert_eq!(app.error_scroll, 1);

    app.handle_key(KeyEvent::from(KeyCode::Char('k')));
    assert_eq!(app.error_scroll, 0);

    // Close resets scroll
    app.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(!app.show_error_popup);
    assert_eq!(app.error_scroll, 0);
  }

  #[test]
  fn test_app_vim_g_cancelled_by_other_keys() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('g')));
    assert!(app.input.vim_g);

    // Any key other than 'g' should cancel the sequence
    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    assert!(!app.input.vim_g);
  }

  #[test]
  fn test_app_handle_feed_update_fetching() {
    let mut app = make_test_app();
    app.handle_feed_update(FeedUpdate::FetchingFeed("Feed A".to_string()));
    assert_eq!(app.current_feed.as_deref(), Some("Feed A"));
  }

  #[test]
  fn test_app_handle_feed_update_error() {
    let mut app = make_test_app();
    app.handle_feed_update(FeedUpdate::FeedError {
      name: "Bad Feed".to_string(),
      error: "timeout".to_string(),
    });
    assert_eq!(app.feed_errors.len(), 1);
    assert_eq!(app.feed_errors[0].name, "Bad Feed");
    assert_eq!(app.feed_errors[0].error, "timeout");
  }

  #[test]
  fn test_app_handle_feed_update_fetch_complete() {
    let mut app = make_test_app();
    app.loading_state.is_loading = true;
    app.handle_feed_update(FeedUpdate::FetchComplete);
    assert!(!app.loading_state.is_loading);
    assert!(app.current_feed.is_none());
  }

  #[test]
  fn test_app_scroll_in_entry_view() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    // Navigate to entry view
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // → BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // → ViewingEntry

    assert_eq!(app.entry_scroll, 0);
    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
    assert_eq!(app.entry_scroll, 1);
    app.handle_key(KeyEvent::from(KeyCode::Char('k')));
    assert_eq!(app.entry_scroll, 0);
  }

  #[test]
  fn test_app_push_error() {
    let mut app = make_test_app();
    app.push_error("Test", "something failed");
    assert_eq!(app.feed_errors.len(), 1);
    assert_eq!(app.feed_errors[0].name, "Test");
    assert_eq!(app.feed_errors[0].error, "something failed");
  }

  // ─── Mark feed as read / confirmation popup tests ─────────────────────

  #[test]
  fn test_app_mark_feed_read_shows_confirmation() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![
        make_entry("Post 1", None, false),
        make_entry("Post 2", None, false),
      ],
    )];
    let mut app = make_app_with_feeds(feeds);

    // Press 'A' while browsing feeds
    app.handle_key(KeyEvent::from(KeyCode::Char('A')));
    assert!(app.show_confirm_popup);
    assert_eq!(app.confirm_feed_name, "Feed A");
  }

  #[test]
  fn test_app_mark_feed_read_no_popup_for_empty_feed() {
    let feeds = vec![make_feed("http://a.com", "Empty Feed", vec![])];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Char('A')));
    assert!(!app.show_confirm_popup);
  }

  #[test]
  fn test_app_mark_feed_read_confirm_yes() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z"), false),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z"), false),
      ],
    )];
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();

    // Save the feed to the cache so mark_feed_read works
    cache.save_feed(&feeds[0], 0, None).unwrap();

    let scratch = test_scratch_dir();
    let mut app = App::new(
      feeds,
      GeneralConfig::default(),
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    );

    // Press 'A' to request mark-as-read
    app.handle_key(KeyEvent::from(KeyCode::Char('A')));
    assert!(app.show_confirm_popup);

    // Confirm with 'y'
    app.handle_key(KeyEvent::from(KeyCode::Char('y')));
    assert!(!app.show_confirm_popup);

    // All entries should now be read
    assert!(app.feeds[0].entries.iter().all(|e| e.read));
  }

  #[test]
  fn test_app_mark_feed_read_confirm_no() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Char('A')));
    assert!(app.show_confirm_popup);

    // Cancel with 'n'
    app.handle_key(KeyEvent::from(KeyCode::Char('n')));
    assert!(!app.show_confirm_popup);

    // Entry should still be unread
    assert!(!app.feeds[0].entries[0].read);
  }

  #[test]
  fn test_app_mark_feed_read_confirm_esc() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Char('A')));
    assert!(app.show_confirm_popup);

    // Cancel with Esc
    app.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(!app.show_confirm_popup);
    assert!(!app.feeds[0].entries[0].read);
  }

  #[test]
  fn test_app_confirm_popup_blocks_other_keys() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Char('A')));
    assert!(app.show_confirm_popup);

    // 'q' should NOT quit while confirm popup is open
    app.handle_key(KeyEvent::from(KeyCode::Char('q')));
    assert!(!app.should_exit());
    assert!(app.show_confirm_popup);
  }

  #[test]
  fn test_app_delete_entry_shows_confirmation() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Char('D')));
    assert!(app.pending_delete.is_some());
    assert_eq!(app.pending_delete.unwrap().message, "Delete \"Post 1\"?");
  }

  #[test]
  fn test_app_delete_entry_confirm_yes_removes_entry() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z"), false),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z"), false),
      ],
    )];
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    cache.save_feed(&feeds[0], 0, None).unwrap();

    let scratch = test_scratch_dir();
    let mut app = App::new(
      feeds,
      GeneralConfig::default(),
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    );

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Char('D')));
    assert!(app.pending_delete.is_some());

    app.handle_key(KeyEvent::from(KeyCode::Char('y')));
    assert!(app.pending_delete.is_none());
    assert_eq!(app.feeds[0].entries.len(), 1);
    assert_eq!(app.feeds[0].entries[0].title, "Post 2");
  }

  #[test]
  fn test_app_delete_entry_confirm_no_keeps_entry() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Char('D')));
    assert!(app.pending_delete.is_some());

    app.handle_key(KeyEvent::from(KeyCode::Char('n')));
    assert!(app.pending_delete.is_none());
    assert_eq!(app.feeds[0].entries.len(), 1);
  }

  #[test]
  fn test_app_delete_last_entry_clamps_selection() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z"), false),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z"), false),
      ],
    )];
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    cache.save_feed(&feeds[0], 0, None).unwrap();

    let scratch = test_scratch_dir();
    let mut app = App::new(
      feeds,
      GeneralConfig::default(),
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    );

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Down)); // select Post 2 (last entry)
    app.handle_key(KeyEvent::from(KeyCode::Char('D')));
    app.handle_key(KeyEvent::from(KeyCode::Char('y')));

    assert_eq!(app.feeds[0].entries.len(), 1);
    assert_eq!(app.entry_list_state.selected(), Some(0));
  }

  #[test]
  fn test_app_delete_entry_while_viewing_returns_to_list() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    cache.save_feed(&feeds[0], 0, None).unwrap();

    let scratch = test_scratch_dir();
    let mut app = App::new(
      feeds,
      GeneralConfig::default(),
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    );

    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // ViewingEntry
    assert_eq!(app.state, AppState::ViewingEntry);

    app.handle_key(KeyEvent::from(KeyCode::Char('D')));
    app.handle_key(KeyEvent::from(KeyCode::Char('y')));

    assert_eq!(app.state, AppState::BrowsingEntries);
    assert!(app.input.current_entry_relative_index.is_none());
    assert!(app.feeds[0].entries.is_empty());
  }

  #[test]
  fn test_app_delete_entry_from_tag_query_view() {
    let mut feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", Some("2024-01-01T00:00:00Z"), false)],
    )];
    feeds[0].tags = Some(vec!["rust".to_string()]);

    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    cache.save_feed(&feeds[0], 0, None).unwrap();

    let scratch = test_scratch_dir();
    let mut app = App::new(
      feeds,
      GeneralConfig::default(),
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    );

    // Switch to the Tags pane and enter the "rust" tag's aggregated query view.
    app.handle_key(KeyEvent::from(KeyCode::Char('t')));
    assert_eq!(app.list_pane, ListPane::Tags);
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.state, AppState::BrowsingEntries);
    assert!(app.display_feeds[app.feed_index].is_query());

    app.handle_key(KeyEvent::from(KeyCode::Char('D')));
    assert!(app.pending_delete.is_some());
    app.handle_key(KeyEvent::from(KeyCode::Char('y')));

    // Removed from the canonical feed...
    assert!(app.feeds[0].entries.is_empty());
    // ...and from the aggregated query view's own entry copy.
    assert!(app.display_feeds[app.feed_index]
      .entries(&app.feeds)
      .is_empty());
  }

  #[test]
  fn test_app_mark_feed_read_from_entry_list() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z"), false),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z"), false),
      ],
    )];
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    cache.save_feed(&feeds[0], 0, None).unwrap();

    let scratch = test_scratch_dir();
    let mut app = App::new(
      feeds,
      GeneralConfig::default(),
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    );

    // Navigate into the entry list
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.state, AppState::BrowsingEntries);

    // Press 'A' from the entry list
    app.handle_key(KeyEvent::from(KeyCode::Char('A')));
    assert!(app.show_confirm_popup);
    assert_eq!(app.confirm_feed_name, "Feed A");

    // Confirm
    app.handle_key(KeyEvent::from(KeyCode::Char('y')));
    assert!(!app.show_confirm_popup);
    assert!(app.feeds[0].entries.iter().all(|e| e.read));
  }

  #[test]
  fn test_app_mark_feed_read_from_entry_view() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z"), false),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z"), false),
      ],
    )];
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    cache.save_feed(&feeds[0], 0, None).unwrap();

    let scratch = test_scratch_dir();
    let mut app = App::new(
      feeds,
      GeneralConfig::default(),
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    );

    // Navigate into entry view
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // ViewingEntry
    assert_eq!(app.state, AppState::ViewingEntry);

    // Press 'A' from within entry view
    app.handle_key(KeyEvent::from(KeyCode::Char('A')));
    assert!(app.show_confirm_popup);

    app.handle_key(KeyEvent::from(KeyCode::Char('y')));
    assert!(app.feeds[0].entries.iter().all(|e| e.read));
  }

  // ─── Search tests ──────────────────────────────────────────────────────

  #[test]
  fn test_search_activated_by_slash() {
    let feeds = vec![make_feed("http://a.com", "Feed A", vec![])];
    let mut app = make_app_with_feeds(feeds);
    assert!(!app.input.search_active);

    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    assert!(app.input.search_active);
    assert!(app.input.search_query.is_empty());
  }

  #[test]
  fn test_search_typing_updates_query() {
    let feeds = vec![
      make_feed("http://a.com", "Alpha Feed", vec![]),
      make_feed("http://b.com", "Beta Feed", vec![]),
    ];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));

    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    assert_eq!(app.input.search_query, "a");
    assert!(app.input.search_matches.contains(&0)); // "Alpha Feed" matches "a"
  }

  #[test]
  fn test_search_escape_clears() {
    let feeds = vec![make_feed("http://a.com", "Feed A", vec![])];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    app.handle_key(KeyEvent::from(KeyCode::Char('x')));
    assert!(app.input.search_active);

    app.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(!app.input.search_active);
    assert!(app.input.search_query.is_empty());
  }

  #[test]
  fn test_search_enter_confirms_and_clears() {
    let feeds = vec![
      make_feed("http://a.com", "Alpha", vec![]),
      make_feed("http://b.com", "Beta", vec![]),
    ];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    app.handle_key(KeyEvent::from(KeyCode::Char('b')));

    // "Beta" should be selected (index 1)
    assert_eq!(app.feed_index, 1);

    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(!app.input.search_active);
    // Selection should remain on "Beta"
    assert_eq!(app.feed_index, 1);
  }

  #[test]
  fn test_search_backspace_removes_char() {
    let feeds = vec![make_feed("http://a.com", "Feed A", vec![])];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    app.handle_key(KeyEvent::from(KeyCode::Char('b')));
    assert_eq!(app.input.search_query, "ab");

    app.handle_key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.input.search_query, "a");
  }

  #[test]
  fn test_search_cursor_arrow_navigation() {
    let feeds = vec![make_feed("http://a.com", "Feed A", vec![])];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    for c in "ac".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    assert_eq!(app.input.search_query, "ac");

    // Move left, then insert mid-string instead of appending.
    app.handle_key(KeyEvent::from(KeyCode::Left));
    app.handle_key(KeyEvent::from(KeyCode::Char('b')));
    assert_eq!(app.input.search_query, "abc");
  }

  #[test]
  fn test_search_not_available_in_entry_view() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // ViewingEntry

    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    assert!(!app.input.search_active); // Should not activate in ViewingEntry
  }

  #[test]
  fn test_search_blocks_normal_keys() {
    let feeds = vec![make_feed("http://a.com", "Feed A", vec![])];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));

    // 'q' should type into search, not quit
    app.handle_key(KeyEvent::from(KeyCode::Char('q')));
    assert!(!app.should_exit());
    assert_eq!(app.input.search_query, "q");
  }

  #[test]
  fn test_search_exact_match_ranked_first() {
    let feeds = vec![
      make_feed("http://a.com", "The Electric Church", vec![]),
      make_feed("http://b.com", "TechCrunch", vec![]),
      make_feed("http://c.com", "Tech", vec![]),
    ];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    for c in "Tech".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }

    assert_eq!(app.feed_index, 2);
    assert_eq!(app.input.search_matches[0], 2); // exact
    assert_eq!(app.input.search_matches[1], 1); // substring
  }

  #[test]
  fn test_search_tab_cycles_next_match() {
    let feeds = vec![
      make_feed("http://a.com", "Alpha", vec![]),
      make_feed("http://b.com", "Alphabet", vec![]),
      make_feed("http://c.com", "Zeta", vec![]),
    ];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    for c in "alph".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }

    assert_eq!(app.input.search_matches.len(), 2);
    assert_eq!(app.input.search_match_cursor, 0);
    let first_selected = app.feed_index;

    app.handle_key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.input.search_match_cursor, 1);
    let second_selected = app.feed_index;
    assert_ne!(first_selected, second_selected);

    app.handle_key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.input.search_match_cursor, 0);
    assert_eq!(app.feed_index, first_selected);
  }

  #[test]
  fn test_search_backtab_cycles_prev_match() {
    let feeds = vec![
      make_feed("http://a.com", "Alpha", vec![]),
      make_feed("http://b.com", "Alphabet", vec![]),
      make_feed("http://c.com", "Zeta", vec![]),
    ];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    for c in "alph".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }

    app.handle_key(KeyEvent::from(KeyCode::BackTab));
    assert_eq!(
      app.input.search_match_cursor,
      app.input.search_matches.len() - 1
    );
  }

  #[test]
  fn test_search_navigation_with_no_matches() {
    let feeds = vec![make_feed("http://a.com", "Alpha", vec![])];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Char('/')));
    for c in "zzz".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    assert!(app.input.search_matches.is_empty());

    app.handle_key(KeyEvent::from(KeyCode::Tab));
    app.handle_key(KeyEvent::from(KeyCode::BackTab));
    assert_eq!(app.input.search_match_cursor, 0);
  }

  // ─── DisplayFeed tests ─────────────────────────────────────────────────

  #[test]
  fn test_display_feed_regular_title() {
    let feeds = vec![make_feed("http://a.com", "Feed A", vec![])];
    let df = DisplayFeed::Regular(0);
    assert_eq!(df.title(&feeds), "Feed A");
  }

  #[test]
  fn test_display_feed_regular_out_of_bounds() {
    let feeds: Vec<Feed> = vec![];
    let df = DisplayFeed::Regular(5);
    assert_eq!(df.title(&feeds), "");
    assert!(df.entries(&feeds).is_empty());
  }

  #[test]
  fn test_display_feed_query_title() {
    let feeds: Vec<Feed> = vec![];
    let df = DisplayFeed::Query {
      name: "All Blogs".to_string(),
      entries: vec![],
    };
    assert_eq!(df.title(&feeds), "All Blogs");
  }

  #[test]
  fn test_display_feed_query_entries() {
    let feeds: Vec<Feed> = vec![];
    let entries = vec![make_entry("Post 1", None, false)];
    let df = DisplayFeed::Query {
      name: "Q".to_string(),
      entries,
    };
    assert_eq!(df.entries(&feeds).len(), 1);
    assert_eq!(df.entries(&feeds)[0].title, "Post 1");
  }

  #[test]
  fn test_display_feed_is_query() {
    assert!(!DisplayFeed::Regular(0).is_query());
    assert!(DisplayFeed::Query {
      name: "Q".to_string(),
      entries: vec![]
    }
    .is_query());
  }

  #[test]
  fn test_display_feed_regular_entries() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let df = DisplayFeed::Regular(0);
    assert_eq!(df.entries(&feeds).len(), 1);
    assert_eq!(df.entries(&feeds)[0].title, "Post 1");
  }

  // ─── LoadingState tests ────────────────────────────────────────────────

  #[test]
  fn test_loading_state_new() {
    let state = LoadingState::new();
    assert!(state.is_loading);
    assert!(state.is_initial_load);
    assert!(state.finish_time.is_none());
    assert!(state.updated_feeds.is_empty());
  }

  #[test]
  fn test_loading_state_idle() {
    let state = LoadingState::idle(5);
    assert!(!state.is_loading);
    assert!(state.finish_time.is_some());
    assert_eq!(state.cached_feed_count, 5);
  }

  #[test]
  fn test_loading_state_start_stop() {
    let mut state = LoadingState::idle(0);
    state.start();
    assert!(state.is_loading);
    assert!(!state.is_initial_load);
    assert!(state.finish_time.is_none());
    assert!(state.updated_feeds.is_empty());

    state.stop();
    assert!(!state.is_loading);
    assert!(state.finish_time.is_some());
  }

  #[test]
  fn test_loading_state_should_show_popup_while_loading() {
    let state = LoadingState::new();
    assert!(state.should_show_popup());
  }

  #[test]
  fn test_loading_state_should_show_popup_after_stop() {
    let mut state = LoadingState::new();
    state.stop();
    assert!(state.should_show_popup());
  }

  #[test]
  fn test_loading_state_spinner_frame_while_loading() {
    let state = LoadingState::new();
    let frame = state.spinner_frame();
    assert!(!frame.is_empty());
  }

  #[test]
  fn test_loading_state_spinner_frame_when_not_loading() {
    let state = LoadingState::idle(0);
    assert_eq!(state.spinner_frame(), "");
  }

  #[test]
  fn test_loading_state_start_clears_updated_feeds() {
    let mut state = LoadingState::new();
    state.updated_feeds.push("Feed A".to_string());
    state.start();
    assert!(state.updated_feeds.is_empty());
  }

  // ─── InputState tests ─────────────────────────────────────────────────

  #[test]
  fn test_input_state_default() {
    let input = InputState::default();
    assert!(!input.vim_g);
    assert!(!input.hide_read);
    assert!(input.current_entry_relative_index.is_none());
  }

  #[test]
  fn test_input_state_cancel_sequence() {
    let mut input = InputState::default();
    input.vim_g = true;
    input.cancel_sequence();
    assert!(!input.vim_g);
  }

  // ─── Add feed popup tests ─────────────────────────────────────────────

  #[test]
  fn test_add_feed_popup_opens_with_a() {
    let mut app = make_test_app();
    assert!(!app.show_add_feed_popup);
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    assert!(app.show_add_feed_popup);
  }

  #[test]
  fn test_add_feed_popup_not_opened_from_entry_list() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);
    app.handle_key(KeyEvent::from(KeyCode::Enter)); // BrowsingEntries
    assert_eq!(app.state, AppState::BrowsingEntries);
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    assert!(!app.show_add_feed_popup);
  }

  #[test]
  fn test_add_feed_popup_esc_closes() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    assert!(app.show_add_feed_popup);
    app.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(!app.show_add_feed_popup);
  }

  #[test]
  fn test_add_feed_popup_typing() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    for c in "https://test.com/rss".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    assert_eq!(app.add_feed_form.url, "https://test.com/rss");
  }

  #[test]
  fn test_add_feed_popup_tab_cycles_fields() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    assert_eq!(app.add_feed_form.focus, AddFeedField::Url);
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.add_feed_form.focus, AddFeedField::Name);
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.add_feed_form.focus, AddFeedField::Tags);
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.add_feed_form.focus, AddFeedField::Refresh);
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.add_feed_form.focus, AddFeedField::Url);
  }

  #[test]
  fn test_add_feed_popup_backtab_cycles_fields() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    assert_eq!(app.add_feed_form.focus, AddFeedField::Url);
    app.handle_key(KeyEvent::from(KeyCode::BackTab));
    assert_eq!(app.add_feed_form.focus, AddFeedField::Refresh);
  }

  #[test]
  fn test_add_feed_popup_backspace_removes_char() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    app.handle_key(KeyEvent::from(KeyCode::Char('h')));
    app.handle_key(KeyEvent::from(KeyCode::Char('i')));
    assert_eq!(app.add_feed_form.url, "hi");
    app.handle_key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.add_feed_form.url, "h");
  }

  #[test]
  fn test_add_feed_popup_cursor_arrow_navigation() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    for c in "ac".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    assert_eq!(app.add_feed_form.url, "ac");
    assert_eq!(app.add_feed_form.url.cursor, 2);

    // Move left, then insert mid-string instead of appending.
    app.handle_key(KeyEvent::from(KeyCode::Left));
    assert_eq!(app.add_feed_form.url.cursor, 1);
    app.handle_key(KeyEvent::from(KeyCode::Char('b')));
    assert_eq!(app.add_feed_form.url, "abc");
    assert_eq!(app.add_feed_form.url.cursor, 2);

    // Home / End jump to the string boundaries.
    app.handle_key(KeyEvent::from(KeyCode::Home));
    assert_eq!(app.add_feed_form.url.cursor, 0);
    app.handle_key(KeyEvent::from(KeyCode::End));
    assert_eq!(app.add_feed_form.url.cursor, 3);

    // Backspacing mid-string removes the character before the cursor, not the last one.
    app.handle_key(KeyEvent::from(KeyCode::Left));
    app.handle_key(KeyEvent::from(KeyCode::Left));
    app.handle_key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.add_feed_form.url, "bc");
  }

  #[test]
  fn test_add_feed_popup_enter_with_empty_url_shows_error() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(app.show_add_feed_popup);
    assert!(app.add_feed_form.error.is_some());
  }

  #[test]
  fn test_add_feed_popup_enter_with_invalid_refresh_shows_error() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    for c in "https://test.com/rss".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    for c in "2x".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(app.show_add_feed_popup);
    assert!(app.add_feed_form.error.is_some());
  }

  #[test]
  fn test_add_feed_popup_blocks_quit() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    app.handle_key(KeyEvent::from(KeyCode::Char('q')));
    // 'q' typed into URL field, not quit
    assert!(!app.should_exit());
    assert_eq!(app.add_feed_form.url, "q");
  }

  #[tokio::test]
  async fn test_add_feed_popup_enter_adds_to_feed_config() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    for c in "https://example.com/feed.xml".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    for c in "My Feed".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    for c in "tech, rust".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Tab));
    for c in "1d".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(!app.show_add_feed_popup);
    assert_eq!(app.feed_config.len(), 1);
    assert_eq!(app.feed_config[0].link, "https://example.com/feed.xml");
    assert_eq!(app.feed_config[0].name.as_deref(), Some("My Feed"));
    let tags = app.feed_config[0].tags.as_ref().unwrap();
    assert!(tags.contains(&"tech".to_string()));
    assert!(tags.contains(&"rust".to_string()));
    assert_eq!(app.feed_config[0].refresh.as_deref(), Some("1d"));

    // The write must land in the isolated scratch dir, never the real
    // ~/.config/shinbun.
    assert_ne!(app.feeds_path, crate::config::get_feeds_path());
    assert_eq!(app.feeds_path.file_name().unwrap(), "feeds.toml");
    let written = std::fs::read_to_string(&app.feeds_path).unwrap();
    let parsed: toml::Value = toml::from_str(&written).unwrap();
    assert_eq!(
      parsed["feeds"][0]["link"].as_str(),
      Some("https://example.com/feed.xml")
    );
  }

  #[tokio::test]
  async fn test_add_feed_popup_optional_fields_empty() {
    let mut app = make_test_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('a')));
    for c in "https://example.com/rss".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert!(!app.show_add_feed_popup);
    assert_eq!(app.feed_config.len(), 1);
    assert!(app.feed_config[0].name.is_none());
    assert!(app.feed_config[0].tags.is_none());
    assert!(app.feed_config[0].refresh.is_none());

    // The write must land in the isolated scratch dir, never the real
    // ~/.config/shinbun.
    assert_ne!(app.feeds_path, crate::config::get_feeds_path());
    assert_eq!(app.feeds_path.file_name().unwrap(), "feeds.toml");
    let written = std::fs::read_to_string(&app.feeds_path).unwrap();
    let parsed: toml::Value = toml::from_str(&written).unwrap();
    assert_eq!(
      parsed["feeds"][0]["link"].as_str(),
      Some("https://example.com/rss")
    );
  }

  #[test]
  fn test_edit_feed_popup_opens_prefilled() {
    let mut app = make_app_with_feeds(vec![make_feed(
      "https://example.com/feed.xml",
      "Example Feed",
      vec![],
    )]);
    app.feed_config = vec![FeedConfig {
      link: "https://example.com/feed.xml".to_string(),
      name: Some("Old Name".to_string()),
      tags: Some(vec!["a".to_string(), "b".to_string()]),
      refresh: Some("1d".to_string()),
    }];

    app.handle_key(KeyEvent::from(KeyCode::Char('E')));

    assert!(app.show_add_feed_popup);
    assert_eq!(app.add_feed_form.url, "https://example.com/feed.xml");
    assert_eq!(app.add_feed_form.name, "Old Name");
    assert_eq!(app.add_feed_form.tags, "a, b");
    assert_eq!(app.add_feed_form.refresh, "1d");
    assert_eq!(
      app.add_feed_form.editing_url.as_deref(),
      Some("https://example.com/feed.xml")
    );
  }

  #[test]
  fn test_edit_feed_popup_not_opened_on_query_feed() {
    let mut app = make_app_with_feeds(vec![make_feed(
      "https://example.com/feed.xml",
      "Example Feed",
      vec![],
    )]);
    app.query_config = vec![QueryFeed {
      name: "All".to_string(),
      query: "*".to_string(),
    }];
    app.display_feeds = vec![DisplayFeed::Query {
      name: "All".to_string(),
      entries: vec![],
    }];
    app.feed_list_state.select(Some(0));

    app.handle_key(KeyEvent::from(KeyCode::Char('E')));

    assert!(!app.show_add_feed_popup);
  }

  #[tokio::test]
  async fn test_edit_feed_popup_enter_updates_feed_config_in_place() {
    let mut app = make_app_with_feeds(vec![make_feed(
      "https://example.com/feed.xml",
      "Example Feed",
      vec![],
    )]);
    app.feed_config = vec![FeedConfig {
      link: "https://example.com/feed.xml".to_string(),
      name: Some("Old Name".to_string()),
      tags: Some(vec!["a".to_string()]),
      refresh: Some("1d".to_string()),
    }];

    app.handle_key(KeyEvent::from(KeyCode::Char('E')));
    // Clear and retype the name field, leaving the URL (and thus the
    // feed_config match key) unchanged.
    app.add_feed_form.focus = AddFeedField::Name;
    while !app.add_feed_form.name.value.is_empty() {
      app.handle_key(KeyEvent::from(KeyCode::Backspace));
    }
    for c in "New Name".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Enter));

    assert!(!app.show_add_feed_popup);
    assert_eq!(app.feed_config.len(), 1);
    assert_eq!(app.feed_config[0].link, "https://example.com/feed.xml");
    assert_eq!(app.feed_config[0].name.as_deref(), Some("New Name"));
  }

  #[tokio::test]
  async fn test_edit_feed_popup_enter_with_changed_url_replaces_entry() {
    let mut app = make_app_with_feeds(vec![make_feed(
      "https://example.com/old.xml",
      "Example Feed",
      vec![],
    )]);
    app.feed_config = vec![FeedConfig {
      link: "https://example.com/old.xml".to_string(),
      name: None,
      tags: None,
      refresh: None,
    }];

    app.handle_key(KeyEvent::from(KeyCode::Char('E')));
    app.add_feed_form.focus = AddFeedField::Url;
    while !app.add_feed_form.url.value.is_empty() {
      app.handle_key(KeyEvent::from(KeyCode::Backspace));
    }
    for c in "https://example.com/new.xml".chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Enter));

    assert!(!app.show_add_feed_popup);
    assert_eq!(app.feed_config.len(), 1);
    assert_eq!(app.feed_config[0].link, "https://example.com/new.xml");
  }

  fn enter_first_entry(app: &mut App) {
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.state, AppState::BrowsingEntries);
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.state, AppState::ViewingEntry);
  }

  #[test]
  fn test_save_popup_opens_with_default_path() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);
    enter_first_entry(&mut app);

    app.handle_key(KeyEvent::from(KeyCode::Char('s')));
    assert!(app.show_save_popup);
    assert_eq!(app.save_entry_form.value, "~/Feed A - Post 1.md");
  }

  #[test]
  fn test_save_popup_uses_configured_entry_save_dir() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    let scratch = test_scratch_dir();
    let mut app = App::new(
      feeds,
      GeneralConfig {
        entry_save_dir: Some("~/Documents/shinbun/".to_string()),
        ..Default::default()
      },
      UiConfig {
        show_borders: true,
        show_read_entries: true,
        show_scrollbar: true,
        ..Default::default()
      },
      vec![],
      vec![],
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    );
    enter_first_entry(&mut app);

    app.handle_key(KeyEvent::from(KeyCode::Char('s')));
    assert_eq!(
      app.save_entry_form.value,
      "~/Documents/shinbun/Feed A - Post 1.md"
    );
  }

  #[test]
  fn test_save_popup_left_right_moves_cursor() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);
    enter_first_entry(&mut app);

    app.handle_key(KeyEvent::from(KeyCode::Char('s')));
    let len = app.save_entry_form.value.chars().count();
    assert_eq!(app.save_entry_form.cursor, len);

    app.handle_key(KeyEvent::from(KeyCode::Left));
    app.handle_key(KeyEvent::from(KeyCode::Left));
    assert_eq!(app.save_entry_form.cursor, len - 2);

    // Typing inserts at the cursor, not at the end.
    app.handle_key(KeyEvent::from(KeyCode::Char('X')));
    assert_eq!(app.save_entry_form.cursor, len - 1);
    assert!(app.save_entry_form.value.contains("X"));
    assert!(!app.save_entry_form.value.ends_with('X'));

    // Moving right past the end clamps at the string length.
    for _ in 0..(len + 5) {
      app.handle_key(KeyEvent::from(KeyCode::Right));
    }
    assert_eq!(
      app.save_entry_form.cursor,
      app.save_entry_form.value.chars().count()
    );

    // Moving left past the start clamps at zero.
    for _ in 0..(len + 5) {
      app.handle_key(KeyEvent::from(KeyCode::Left));
    }
    assert_eq!(app.save_entry_form.cursor, 0);
  }

  #[test]
  fn test_save_popup_backspace_deletes_before_cursor() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);
    enter_first_entry(&mut app);

    app.handle_key(KeyEvent::from(KeyCode::Char('s')));
    app.save_entry_form.value = "abc".to_string();
    app.save_entry_form.cursor = 2; // between 'b' and 'c'

    app.handle_key(KeyEvent::from(KeyCode::Backspace));
    assert_eq!(app.save_entry_form.value, "ac");
    assert_eq!(app.save_entry_form.cursor, 1);
  }

  #[test]
  fn test_save_popup_escape_cancels() {
    let feeds = vec![make_feed(
      "http://a.com",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];
    let mut app = make_app_with_feeds(feeds);
    enter_first_entry(&mut app);

    app.handle_key(KeyEvent::from(KeyCode::Char('s')));
    app.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(!app.show_save_popup);
    assert!(app.save_entry_form.value.is_empty());
  }

  #[test]
  fn test_save_popup_writes_frontmatter_and_content() {
    let mut entry = make_entry("Post 1", Some("2024-01-01T00:00:00Z"), false);
    entry.text = "Body text".to_string();
    entry.links = vec!["https://example.com/post-1".to_string()];
    let feeds = vec![make_feed("http://a.com", "Feed A", vec![entry])];
    let mut app = make_app_with_feeds(feeds);
    enter_first_entry(&mut app);

    app.handle_key(KeyEvent::from(KeyCode::Char('s')));

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.md");
    app.save_entry_form.value.clear();
    for c in target.to_str().unwrap().chars() {
      app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Enter));

    assert!(!app.show_save_popup);
    let written = std::fs::read_to_string(&target).unwrap();
    assert!(written.starts_with("---\n"));
    assert!(written.contains("title: \"Post 1\"\n"));
    assert!(written.contains("feed: \"Feed A\"\n"));
    assert!(written.contains("published: \"2024-01-01T00:00:00Z\"\n"));
    assert!(written.contains("link: \"https://example.com/post-1\"\n"));
    assert!(written.ends_with("---\n\nBody text"));
  }

  // ─── Queries, favourites, marks and refresh stability ──────────────────

  /// App whose feeds are also in its cache, as after a normal startup.
  fn make_cached_app(feeds: Vec<Feed>, queries: Vec<QueryFeed>) -> App {
    let (tx, _rx) = mpsc::unbounded_channel();
    let cache = crate::cache::FeedCache::new_in_memory().unwrap();
    for (i, feed) in feeds.iter().enumerate() {
      cache.save_feed(feed, i, None).unwrap();
    }
    let feeds = cache.load_all_feeds().unwrap();
    let scratch = test_scratch_dir();
    App::new(
      feeds,
      GeneralConfig::default(),
      UiConfig {
        show_read_entries: true,
        ..Default::default()
      },
      vec![],
      queries,
      tx,
      cache,
      scratch.join("feeds.toml"),
      scratch.join("images"),
      test_picker(),
    )
  }

  /// Feed with entries `A`, `B`, `C`…, newest first.
  fn lettered_feed(url: &str, count: u8) -> Feed {
    let entries = (0..count)
      .map(|i| {
        make_entry(
          &char::from(b'A' + i).to_string(),
          Some(&format!("2024-01-{:02}T00:00:00Z", 28 - i)),
          false,
        )
      })
      .collect();
    make_feed(url, url, entries)
  }

  fn press(app: &mut App, keys: &str) {
    for c in keys.chars() {
      app.handle_key(KeyEvent::from(match c {
        '\n' => KeyCode::Enter,
        '\x1b' => KeyCode::Esc,
        '\x08' => KeyCode::Backspace,
        c => KeyCode::Char(c),
      }));
    }
  }

  fn press_ctrl(app: &mut App, c: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
  }

  fn draw(app: &mut App) -> String {
    let backend = ratatui::backend::TestBackend::new(100, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    terminal.backend().to_string()
  }

  /// Titles in the open list, in order, ignoring the hide-read filter.
  fn listed(app: &App) -> Vec<&str> {
    app.display_feeds[app.feed_index]
      .entries(&app.feeds)
      .iter()
      .map(|e| e.title.as_str())
      .collect()
  }

  fn open_title(app: &App) -> &str {
    listed(app)[app.input.current_entry_relative_index.unwrap()]
  }

  fn selected_title(app: &App) -> &str {
    listed(app)[app.resolve_current_entry_idx().unwrap()]
  }

  /// The same feed as re-fetched later, with one newer entry on top.
  fn with_newer_entry(mut feed: Feed) -> Feed {
    let newer = make_entry("Newer", Some("2024-02-01T00:00:00Z"), false);
    feed.entries.insert(0, newer);
    feed
  }

  #[test]
  fn test_refresh_keeps_selected_and_open_entry() {
    let feed = lettered_feed("http://a", 3);
    for update in [
      FeedUpdate::UpdateSingle(with_newer_entry(feed.clone())),
      FeedUpdate::Replace(vec![with_newer_entry(feed.clone())]),
    ] {
      let mut app = make_cached_app(vec![feed.clone()], vec![]);
      press(&mut app, "\nj");
      app.handle_feed_update(update.clone());
      assert_eq!(listed(&app), ["Newer", "A", "B", "C"]);
      assert_eq!(selected_title(&app), "B");

      let mut app = make_cached_app(vec![feed.clone()], vec![]);
      press(&mut app, "\nj\n");
      app.handle_feed_update(update);
      assert_eq!(app.state, AppState::ViewingEntry);
      assert_eq!(open_title(&app), "B");
      press(&mut app, "h");
      assert_eq!(selected_title(&app), "B");
    }
  }

  #[test]
  fn test_refresh_keeps_open_entry_that_left_the_query() {
    let feed = lettered_feed("http://a", 3);
    let mut app = make_cached_app(vec![feed.clone()], vec![]);
    press(&mut app, "s+unread\nj\n");
    draw(&mut app); // Short entry: reaching its bottom marks it read.
    assert!(app.feeds[0].entries[1].read);

    app.handle_feed_update(FeedUpdate::UpdateSingle(with_newer_entry(feed)));
    assert_eq!(app.state, AppState::ViewingEntry);
    assert_eq!(open_title(&app), "B");

    // Once closed, the next rebuild drops it.
    press(&mut app, "h");
    app.handle_feed_update(FeedUpdate::FetchComplete);
    assert_eq!(listed(&app), ["Newer", "A", "C"]);
  }

  #[test]
  fn test_refresh_removing_open_feed_returns_to_feed_list() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 1)], vec![]);
    press(&mut app, "\n\n");
    app.cache.remove_dead_feeds(&[]).unwrap();
    app.handle_feed_update(FeedUpdate::FetchComplete);
    assert_eq!(app.state, AppState::BrowsingFeeds);
    draw(&mut app);
  }

  #[test]
  fn test_query_prompt_filters_by_tag_and_returns() {
    let mut rust = make_feed("http://r", "Rust", vec![make_entry("R", None, false)]);
    rust.tags = Some(vec!["blog".into()]);
    let mut lisp = make_feed("http://l", "Lisp", vec![make_entry("L", None, false)]);
    lisp.tags = Some(vec!["blog".into(), "emacs".into()]);
    let mut app = make_cached_app(vec![rust, lisp], vec![]);

    press(&mut app, "js+blog -emacs");
    assert!(draw(&mut app).contains("[1 matching]"));
    press(&mut app, "\n");
    assert_eq!(app.state, AppState::BrowsingEntries);
    assert_eq!(listed(&app), ["R"]);

    // Pre-filled for refining; Esc leaves the view as it was.
    press(&mut app, "s");
    assert_eq!(app.input.query_input, "+blog -emacs");
    press(&mut app, "\x1b");
    assert_eq!(listed(&app), ["R"]);

    press(&mut app, "h");
    assert_eq!(app.state, AppState::BrowsingFeeds);
    assert_eq!(app.feed_index, 1);
    assert!(app.active_query.is_none());
  }

  #[test]
  fn test_query_prompt_rejects_malformed_query() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 1)], vec![]);
    press(&mut app, "s@soon\n");
    assert!(app.input.query_active);
    assert_eq!(app.state, AppState::BrowsingFeeds);
    assert!(draw(&mut app).contains("invalid age '@soon'"));
    // Typing must not trigger normal key bindings.
    press(&mut app, "q");
    assert!(!app.should_exit());
  }

  #[test]
  fn test_malformed_config_query_is_reported() {
    let app = make_cached_app(
      vec![],
      vec![QueryFeed {
        name: "Broken".into(),
        query: "+".into(),
      }],
    );
    assert_eq!(app.feed_errors.len(), 1);
    assert!(app.feed_errors[0].name.contains("Broken"));
  }

  #[tokio::test]
  async fn test_refresh_selected_works_in_open_query() {
    let mut app = make_cached_app(vec![lettered_feed("http://127.0.0.1:1", 1)], vec![]);
    app.feed_config = vec![FeedConfig {
      link: "http://127.0.0.1:1".into(),
      ..Default::default()
    }];
    press(&mut app, "s+unread\nr");
    assert!(app.loading_state.is_loading);
  }

  #[test]
  fn test_favourite_toggle_and_view() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 3)], vec![]);
    press(&mut app, "\njf");
    assert!(app.feeds[0].entries[1].starred);
    assert!(draw(&mut app).contains("★ B"));

    press(&mut app, "hF");
    assert_eq!(listed(&app), ["B"]);
    assert!(draw(&mut app).contains("Favourites"));

    press(&mut app, "\n");
    assert!(draw(&mut app).contains("★ B"));
    press(&mut app, "f");
    assert!(!app.cache.load_all_feeds().unwrap()[0].entries[1].starred);
  }

  #[test]
  fn test_archived_feed_only_shows_in_favourites() {
    let mut gone = lettered_feed("http://gone", 2);
    gone.tags = Some(vec!["old".into()]);
    let mut app = make_cached_app(vec![gone, lettered_feed("http://a", 1)], vec![]);
    press(&mut app, "\nfh");
    app.cache.remove_dead_feeds(&["http://a"]).unwrap();
    app.handle_feed_update(FeedUpdate::FetchComplete);

    assert_eq!(app.display_feeds.len(), 1);
    assert_eq!(app.display_feeds[0].title(&app.feeds), "http://a");
    assert!(app.tag_list.is_empty());
    press(&mut app, "F");
    assert_eq!(listed(&app), ["A"]);
    // Still a normal entry: it can be opened and deleted.
    press(&mut app, "\nDy");
    assert!(listed(&app).is_empty());
  }

  #[test]
  fn test_batch_delete_and_undo() {
    let feed = lettered_feed("http://a", 5);
    let mut app = make_cached_app(vec![feed.clone()], vec![]);
    press(&mut app, "\nf  "); // favourite A, mark A and B
    assert_eq!(app.marked_entries.len(), 2);
    let screen = draw(&mut app);
    assert!(screen.contains("● ★ A") && screen.contains("2 marked"));

    press(&mut app, "D");
    assert!(draw(&mut app).contains("Delete 2 entries (1 favourite)?"));
    press(&mut app, "y");
    assert_eq!(listed(&app), ["C", "D", "E"]);
    assert!(app.marked_entries.is_empty());

    press(&mut app, "Dy"); // nothing marked: only the selected entry (E or C)
    assert_eq!(listed(&app).len(), 2);

    press_ctrl(&mut app, 'z');
    assert_eq!(listed(&app), ["C", "D", "E"]);
    press_ctrl(&mut app, 'z');
    assert_eq!(listed(&app), ["A", "B", "C", "D", "E"]);
    assert!(app.feeds[0].entries[0].starred);
    press_ctrl(&mut app, 'z'); // nothing left to undo

    app.handle_feed_update(FeedUpdate::UpdateSingle(feed));
    assert_eq!(listed(&app).len(), 5);
  }

  #[test]
  fn test_undo_after_deleting_everything_restores_selection() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 2)], vec![]);
    press(&mut app, "\nVDy");
    assert_eq!(app.entry_list_state.selected(), None);
    press_ctrl(&mut app, 'z');
    assert_eq!(app.entry_list_state.selected(), Some(0));
  }

  #[test]
  fn test_mark_all_toggles_and_esc_clears() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 3)], vec![]);
    press(&mut app, "\n V");
    assert_eq!(app.marked_entries.len(), 3);
    press(&mut app, "V");
    assert!(app.marked_entries.is_empty());
    press(&mut app, " \x1b");
    assert!(app.marked_entries.is_empty());
    press(&mut app, " h");
    assert!(app.marked_entries.is_empty());
  }

  #[test]
  fn test_toggle_read_on_mixed_marks_sets_all() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 3)], vec![]);
    press(&mut app, "\nmVm");
    assert!(app.feeds[0].entries.iter().all(|e| e.read));
    press(&mut app, "m");
    assert!(app.feeds[0].entries.iter().all(|e| !e.read));
  }

  #[test]
  fn test_hidden_entries_are_never_acted_on() {
    // Marked, then hidden by toggling the filter.
    let mut app = make_cached_app(vec![lettered_feed("http://a", 3)], vec![]);
    press(&mut app, "\nm uDy");
    assert_eq!(listed(&app).len(), 2);
    assert!(listed(&app).contains(&"A"));

    // Marked, then hidden because the action itself made them read.
    let mut app = make_cached_app(vec![lettered_feed("http://a", 3)], vec![]);
    press(&mut app, "\nu  m");
    assert!(app.marked_entries.is_empty());
    press(&mut app, "Dy");
    assert_eq!(listed(&app), ["A", "B"]);
  }

  #[test]
  fn test_half_page_movement_does_not_toggle_hide_read() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 26)], vec![]);
    press(&mut app, "\n");
    draw(&mut app); // 24 rows, so half a page is 10
    press_ctrl(&mut app, 'd');
    assert_eq!(app.entry_list_state.selected(), Some(10));
    app.handle_key(KeyEvent::from(KeyCode::PageDown));
    app.handle_key(KeyEvent::from(KeyCode::PageDown));
    assert_eq!(app.entry_list_state.selected(), Some(25));
    press_ctrl(&mut app, 'u');
    assert_eq!(app.entry_list_state.selected(), Some(15));
    assert!(!app.input.hide_read);
  }

  #[test]
  fn test_half_page_in_empty_lists() {
    let mut app = make_cached_app(vec![], vec![]);
    press_ctrl(&mut app, 'd');
    press(&mut app, "t");
    press_ctrl(&mut app, 'd');
    press_ctrl(&mut app, 'u');
    assert_eq!(app.feed_index, 0);
  }

  #[test]
  fn test_step_between_entries_in_reader() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 3)], vec![]);
    press(&mut app, "\n\nK");
    assert_eq!(open_title(&app), "A");
    press(&mut app, "JJJ");
    assert_eq!(open_title(&app), "C");
    press(&mut app, "K");
    assert_eq!(open_title(&app), "B");
    press(&mut app, "h");
    assert_eq!(selected_title(&app), "B");
  }

  #[test]
  fn test_step_between_entries_with_read_hidden() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 3)], vec![]);
    press(&mut app, "\nu\n");
    // Each render reaches the bottom and marks the open entry read, hiding it.
    for expected in ["A", "B", "C"] {
      draw(&mut app);
      assert_eq!(open_title(&app), expected);
      press(&mut app, "J");
    }
    assert_eq!(open_title(&app), "C");
    press(&mut app, "K"); // everything else is hidden
    assert_eq!(open_title(&app), "C");
    press(&mut app, "h");
    assert_eq!(app.entry_list_state.selected(), None);
  }

  #[test]
  fn test_add_feed_rejected_while_loading_changes_nothing() {
    let mut app = make_cached_app(vec![], vec![]);
    press(&mut app, "ahttp://x");
    app.loading_state.is_loading = true;
    press(&mut app, "\n\n");
    assert!(app.show_add_feed_popup);
    assert!(app.add_feed_form.error.is_some());
    assert!(app.feed_config.is_empty());
  }

  #[test]
  fn test_tag_view_can_be_refined_in_prompt() {
    let mut rust = make_feed("http://r", "Rust", vec![make_entry("R", None, false)]);
    rust.tags = Some(vec!["blog".into()]);
    let mut lisp = make_feed("http://l", "Lisp", vec![make_entry("L", None, false)]);
    lisp.tags = Some(vec!["blog".into(), "emacs".into()]);
    let mut app = make_cached_app(vec![rust, lisp], vec![]);
    press(&mut app, "t\n");
    assert_eq!(listed(&app).len(), 2);
    press(&mut app, "s -emacs\n");
    assert_eq!(listed(&app), ["R"]);
  }

  #[test]
  fn test_keys_do_nothing_when_every_entry_is_hidden() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 2)], vec![]);
    press(&mut app, "\nVmu");
    assert!(app.visible_entry_indices().is_empty());
    press(&mut app, "Gf mD");
    assert!(app.pending_delete.is_none());
    assert!(app.marked_entries.is_empty());
    assert!(app.feeds[0].entries.iter().all(|e| e.read && !e.starred));
  }

  #[test]
  fn test_marks_survive_opening_an_entry() {
    let mut app = make_cached_app(vec![lettered_feed("http://a", 3)], vec![]);
    press(&mut app, "\n  \n\x1bh");
    assert_eq!(app.state, AppState::BrowsingEntries);
    assert_eq!(app.marked_entries.len(), 2);
  }

  #[test]
  fn test_favourites_and_read_queries_ignore_hide_read() {
    let queries = vec![QueryFeed {
      name: "Done".into(),
      query: "-unread".into(),
    }];
    let mut app = make_cached_app(vec![lettered_feed("http://a", 3)], queries);
    press(&mut app, "j\nmfh"); // A is read and a favourite
    press(&mut app, "u");

    // Favourites, a typed query and a configured one all show the read entry.
    press(&mut app, "F");
    assert_eq!(app.visible_entry_indices().len(), 1);
    assert!(draw(&mut app).contains("★ A"));
    press(&mut app, "hs-unread\n");
    assert_eq!(app.visible_entry_indices().len(), 1);
    press(&mut app, "hk\n");
    assert_eq!(selected_title(&app), "A");
    assert!(draw(&mut app).contains("★ A"));

    // A +unread view follows the filter: on, a read entry goes right away.
    for query in ["+unread", "+unread -starred"] {
      press(&mut app, &format!("hs{query}\n"));
      assert_eq!(app.visible_entry_indices().len(), 2);
      press(&mut app, "m");
      assert_eq!(app.visible_entry_indices().len(), 1);
      press(&mut app, "um"); // Off, it is still listed; make it unread again.
      assert_eq!(app.visible_entry_indices().len(), 2);
      press(&mut app, "mm");
      assert_eq!(app.visible_entry_indices().len(), 2);
      press(&mut app, "u");
    }
    press(&mut app, "m");

    // Other queries and regular feeds still hide read entries.
    press(&mut app, "hs*\n");
    assert_eq!(app.visible_entry_indices().len(), 1);
    press(&mut app, "hj\n");
    assert_eq!(app.visible_entry_indices().len(), 1);
  }
}
