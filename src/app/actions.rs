use super::types::{AppState, DisplayFeed, FeedUpdate, ListPane};
use super::App;
use crate::config::{parse_refresh_interval, write_feeds, Feed as FeedConfig};
use crate::feeds;
use crate::image_cache::{decode_data_url, decode_image, DecodedImage, DiskImageCache};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::process::Command;
use std::sync::Arc;
use tokio::sync::Semaphore;

impl App {
  // Browser / player helpers
  pub(super) fn spawn_cmd(cmd: &str, url: &str) -> Result<(), String> {
    let mut parts = cmd.split_whitespace();
    if let Some(bin) = parts.next() {
      let args: Vec<&str> = parts.collect();
      Command::new(bin)
        .args(args)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch '{}': {}", cmd, e))?;
    }
    Ok(())
  }

  /// Open the first link of the currently selected entry in a browser.
  pub(super) fn open_current_entry_in_browser(&mut self) {
    let Some(real_idx) = self.resolve_current_entry_idx() else {
      return;
    };
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    let Some(entry) = df.entries(&self.feeds).get(real_idx) else {
      return;
    };
    let Some(url) = entry.links.first() else {
      return;
    };

    let result = if let Some(ref cmd) = self.general_config.browser {
      Self::spawn_cmd(cmd, url)
    } else {
      open::that(url).map_err(|e| format!("Failed to open URL in default browser: {}", e))
    };
    if let Err(e) = result {
      self.push_error("Browser", e);
    }
  }

  /// Open the currently selected link from the links popup in a browser.
  pub(super) fn open_selected_link(&mut self) {
    let Some(real_idx) = self.resolve_current_entry_idx() else {
      return;
    };
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    let Some(entry) = df.entries(&self.feeds).get(real_idx) else {
      return;
    };
    let selected = self.links_selected.min(entry.links.len().saturating_sub(1));
    let Some(url) = entry.links.get(selected) else {
      return;
    };

    let result = if let Some(ref cmd) = self.general_config.browser {
      Self::spawn_cmd(cmd, url)
    } else {
      open::that(url).map_err(|e| format!("Failed to open URL in default browser: {}", e))
    };
    if let Err(e) = result {
      self.push_error("Browser", e);
    }
  }

  /// Write text to the system clipboard, suppressing arboard's Drop warning.
  #[cfg(not(target_os = "android"))]
  pub(super) fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set_text(text).map_err(|e| e.to_string())?;
    // Forget the clipboard to prevent its Drop impl from printing to stderr
    // on X11 when dropped within 100ms of writing (arboard warns about
    // clipboard managers potentially missing the content).
    std::mem::forget(cb);
    Ok(())
  }

  /// Write text to the system clipboard via the Termux:API `termux-clipboard-set`
  /// helper, since arboard has no Android backend.
  #[cfg(target_os = "android")]
  pub(super) fn copy_to_clipboard(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("termux-clipboard-set")
      .stdin(Stdio::piped())
      .spawn()
      .map_err(|e| {
        format!("termux-clipboard-set not found (install the termux-api package): {e}")
      })?;
    child
      .stdin
      .take()
      .expect("stdin was piped")
      .write_all(text.as_bytes())
      .map_err(|e| e.to_string())?;
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
      Ok(())
    } else {
      Err(
        "termux-clipboard-set exited with an error (is the Termux:API app installed?)".to_string(),
      )
    }
  }

  /// Yank the current entry's first link to the clipboard.
  pub(super) fn yank_entry_link(&mut self) {
    let Some(real_idx) = self.resolve_current_entry_idx() else {
      return;
    };
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    let Some(entry) = df.entries(&self.feeds).get(real_idx) else {
      return;
    };
    let Some(url) = entry.links.first() else {
      return;
    };
    if let Err(e) = Self::copy_to_clipboard(url) {
      self.push_error("Clipboard", format!("Failed to copy link: {}", e));
    }
  }

  /// Yank the selected link from the links popup to the clipboard.
  pub(super) fn yank_selected_link(&mut self) {
    let Some(real_idx) = self.resolve_current_entry_idx() else {
      return;
    };
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    let Some(entry) = df.entries(&self.feeds).get(real_idx) else {
      return;
    };
    let selected = self.links_selected.min(entry.links.len().saturating_sub(1));
    let Some(url) = entry.links.get(selected) else {
      return;
    };
    if let Err(e) = Self::copy_to_clipboard(url) {
      self.push_error("Clipboard", format!("Failed to copy link: {}", e));
    }
  }

  /// Queue background HTTP fetches for every image URL found in the current entry's text.
  /// Already-cached or in-flight images are skipped, and failed URLs are not
  /// retried within a session. Each successful fetch sends `ImageReady` over
  /// the feed channel so `handle_feed_update` can store the decoded image.
  pub(super) fn queue_entry_images(&mut self) {
    let Some(real_idx) = self.input.current_entry_relative_index else {
      return;
    };
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    let Some(entry) = df.entries(&self.feeds).get(real_idx) else {
      return;
    };
    let urls = crate::content::markdown::extract_image_urls(&entry.text);
    self.queue_image_urls(urls);
  }

  /// Queue background fetches for `urls` (images of the current entry),
  /// skipping cached, in-flight and previously failed ones.
  pub(super) fn queue_image_urls(&mut self, urls: Vec<String>) {
    let referer = self.input.current_entry_relative_index.and_then(|idx| {
      let df = self.display_feeds.get(self.feed_index)?;
      df.entries(&self.feeds).get(idx)?.links.first().cloned()
    });
    for url in urls {
      if self.image_cache.contains_key(&url)
        || self.image_failed.contains(&url)
        || !self.image_pending.insert(url.clone())
      {
        continue;
      }
      let tx = self.feed_tx.clone();
      let referer = referer.clone();
      let disk = self.image_disk_cache.clone();
      let semaphore = self.image_semaphore.clone();
      tokio::spawn(async move {
        match fetch_and_decode(semaphore, disk, url.clone(), referer).await {
          Ok(img) => {
            let _ = tx.send(FeedUpdate::ImageReady { url, image: img });
          }
          Err(error) => {
            let _ = tx.send(FeedUpdate::ImageError { url, error });
          }
        }
      });
    }
  }

  /// Open the add-feed popup pre-filled with the currently selected feed's
  /// config, so its URL, name, tags and refresh interval can be changed.
  /// No-ops outside `BrowsingFeeds` / the feeds pane, or on a query feed
  /// (which has no single `feed_config` entry to edit).
  pub(super) fn open_edit_feed_popup(&mut self) {
    if self.state != AppState::BrowsingFeeds || self.list_pane != ListPane::Feeds {
      return;
    }

    let selected = self.feed_list_state.selected().unwrap_or(0);
    let Some(DisplayFeed::Regular(i)) = self.display_feeds.get(selected) else {
      return;
    };
    let Some(url) = self.feeds.get(*i).map(|f| f.url.clone()) else {
      return;
    };
    let Some(fc) = self.feed_config.iter().find(|fc| fc.link == url) else {
      return;
    };

    self.add_feed_form.clear();
    self.add_feed_form.url.set_value(fc.link.clone());
    self
      .add_feed_form
      .name
      .set_value(fc.name.clone().unwrap_or_default());
    self
      .add_feed_form
      .tags
      .set_value(fc.tags.clone().unwrap_or_default().join(", "));
    self
      .add_feed_form
      .refresh
      .set_value(fc.refresh.clone().unwrap_or_default());
    self.add_feed_form.editing_url = Some(fc.link.clone());
    self.show_add_feed_popup = true;
  }

  /// Handle a keypress while the add-feed popup is open.
  pub(super) fn handle_add_feed_key(&mut self, key: KeyEvent) {
    match key.code {
      KeyCode::Esc => {
        self.show_add_feed_popup = false;
        self.add_feed_form.clear();
      }
      KeyCode::Tab => {
        self.add_feed_form.focus = self.add_feed_form.focus.next();
        self.add_feed_form.error = None;
      }
      KeyCode::BackTab => {
        self.add_feed_form.focus = self.add_feed_form.focus.prev();
        self.add_feed_form.error = None;
      }
      KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
        self.add_feed_form.focus = self.add_feed_form.focus.next();
        self.add_feed_form.error = None;
      }
      KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
        self.add_feed_form.focus = self.add_feed_form.focus.prev();
        self.add_feed_form.error = None;
      }
      KeyCode::Backspace => {
        self.add_feed_form.active_buffer().backspace();
        self.add_feed_form.error = None;
      }
      KeyCode::Left => {
        self.add_feed_form.active_buffer().move_left();
      }
      KeyCode::Right => {
        self.add_feed_form.active_buffer().move_right();
      }
      KeyCode::Home => {
        self.add_feed_form.active_buffer().move_home();
      }
      KeyCode::End => {
        self.add_feed_form.active_buffer().move_end();
      }
      KeyCode::Enter => {
        let url = self.add_feed_form.url.trim().to_string();
        if url.is_empty() {
          self.add_feed_form.error = Some("URL is required".to_string());
          return;
        }

        let name = {
          let s = self.add_feed_form.name.trim().to_string();
          if s.is_empty() {
            None
          } else {
            Some(s)
          }
        };

        let tags = {
          let raw = &self.add_feed_form.tags;
          let v: Vec<String> = raw
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
          if v.is_empty() {
            None
          } else {
            Some(v)
          }
        };

        let refresh = {
          let s = self.add_feed_form.refresh.trim().to_string();
          if s.is_empty() {
            None
          } else if parse_refresh_interval(&s).is_none() {
            self.add_feed_form.error =
              Some("Invalid refresh format (use e.g. 1h, 3d, 1w)".to_string());
            return;
          } else {
            Some(s)
          }
        };

        let new_feed = FeedConfig {
          link: url,
          name,
          tags,
          refresh,
        };

        let action_label = if self.add_feed_form.is_editing() {
          "Edit Feed"
        } else {
          "Add Feed"
        };

        // Checked before touching feed_config, so a rejected submit can be retried.
        if self.loading_state.is_loading {
          self.add_feed_form.error = Some("A fetch is already in progress".to_string());
          return;
        }

        if let Some(orig_url) = self.add_feed_form.editing_url.clone() {
          match self.feed_config.iter().position(|fc| fc.link == orig_url) {
            Some(pos) => self.feed_config[pos] = new_feed.clone(),
            None => self.feed_config.push(new_feed.clone()),
          }
        } else {
          self.feed_config.push(new_feed.clone());
        }

        if let Err(e) = write_feeds(&self.feeds_path, &self.feed_config) {
          self.push_error(action_label, format!("Failed to save feeds.toml: {}", e));
        }

        // If editing changed the feed's URL, drop the now-orphaned cache row
        // for the old URL immediately rather than waiting for the next
        // startup prune — otherwise the stale feed lingers in the list.
        let active_urls: Vec<&str> = self.feed_config.iter().map(|fc| fc.link.as_str()).collect();
        if let Err(e) = self.cache.remove_dead_feeds(&active_urls) {
          self.push_error(action_label, format!("Failed to prune old feed: {}", e));
        }

        let tx = self.feed_tx.clone();
        let feeds_to_fetch = vec![new_feed];
        tokio::spawn(async move {
          feeds::fetch_feeds_subset_with_progress(feeds_to_fetch, tx).await;
        });

        self.loading_state.start();
        self.show_add_feed_popup = false;
        self.add_feed_form.clear();
      }
      KeyCode::Char(c) => {
        self.add_feed_form.active_buffer().insert_char(c);
        self.add_feed_form.error = None;
      }
      _ => {}
    }
  }

  /// Open the media attachment of the currently selected entry.
  pub(super) fn open_media_in_player(&mut self) {
    let Some(real_idx) = self.resolve_current_entry_idx() else {
      return;
    };
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    let Some(entry) = df.entries(&self.feeds).get(real_idx) else {
      return;
    };
    let Some(url) = &entry.media else { return };

    let result = if let Some(ref cmd) = self.general_config.media_player {
      Self::spawn_cmd(cmd, url)
    } else {
      open::that(url).map_err(|e| format!("Failed to open media URL with OS default: {}", e))
    };
    if let Err(e) = result {
      self.push_error("Media player", e);
    }
  }

  /// Expand a leading `~` (or `~/...`) in `path` to the user's home directory.
  fn expand_tilde(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
      if let Some(home) = dirs::home_dir() {
        return home.join(rest);
      }
    } else if path == "~" {
      if let Some(home) = dirs::home_dir() {
        return home;
      }
    }
    std::path::PathBuf::from(path)
  }

  /// Replace path separators and other filesystem-unfriendly characters in a
  /// title so it's safe to use as a single path segment.
  fn sanitize_filename_part(s: &str) -> String {
    s.chars()
      .map(|c| if c == '/' || c == '\\' { '-' } else { c })
      .collect()
  }

  fn escape_yaml_string(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
  }

  /// Build the YAML frontmatter + markdown body written when saving an entry.
  fn build_entry_markdown(entry: &feeds::FeedEntry, feed_name: &str) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!(
      "title: \"{}\"\n",
      Self::escape_yaml_string(&entry.title)
    ));
    out.push_str(&format!(
      "feed: \"{}\"\n",
      Self::escape_yaml_string(feed_name)
    ));
    if let Some(published) = &entry.published {
      out.push_str(&format!(
        "published: \"{}\"\n",
        Self::escape_yaml_string(published)
      ));
    }
    if let Some(link) = entry.links.first() {
      out.push_str(&format!("link: \"{}\"\n", Self::escape_yaml_string(link)));
    }
    out.push_str("---\n\n");
    out.push_str(&entry.text);
    out
  }

  /// Open the save-entry popup, pre-filled with a default `~/<Feed> - <Title>.md` path.
  pub(super) fn open_save_popup(&mut self) {
    let Some(real_idx) = self.resolve_current_entry_idx() else {
      return;
    };
    let Some(df) = self.display_feeds.get(self.feed_index) else {
      return;
    };
    let Some(entry) = df.entries(&self.feeds).get(real_idx) else {
      return;
    };

    let feed_name = entry
      .feed_title
      .clone()
      .unwrap_or_else(|| df.title(&self.feeds).to_string());

    let default_name = format!(
      "{} - {}.md",
      Self::sanitize_filename_part(&feed_name),
      Self::sanitize_filename_part(&entry.title)
    );

    let save_dir = self.general_config.entry_save_dir.as_deref().unwrap_or("~");
    let save_dir = save_dir.trim_end_matches('/');

    self.save_entry_form.clear();
    self
      .save_entry_form
      .set_path(format!("{}/{}", save_dir, default_name));
    self.show_save_popup = true;
  }

  pub(super) fn handle_save_entry_key(&mut self, key: KeyEvent) {
    match key.code {
      KeyCode::Esc => {
        self.show_save_popup = false;
        self.save_entry_form.clear();
      }
      KeyCode::Left => {
        self.save_entry_form.move_left();
      }
      KeyCode::Right => {
        self.save_entry_form.move_right();
      }
      KeyCode::Backspace => {
        self.save_entry_form.backspace();
        self.save_entry_form.error = None;
      }
      KeyCode::Enter => {
        let path = self.save_entry_form.value.trim().to_string();
        if path.is_empty() {
          self.save_entry_form.error = Some("Path is required".to_string());
          return;
        }

        let Some(real_idx) = self.resolve_current_entry_idx() else {
          self.show_save_popup = false;
          self.save_entry_form.clear();
          return;
        };
        let Some(df) = self.display_feeds.get(self.feed_index) else {
          self.show_save_popup = false;
          self.save_entry_form.clear();
          return;
        };
        let Some(entry) = df.entries(&self.feeds).get(real_idx) else {
          self.show_save_popup = false;
          self.save_entry_form.clear();
          return;
        };

        let feed_name = entry
          .feed_title
          .clone()
          .unwrap_or_else(|| df.title(&self.feeds).to_string());
        let contents = Self::build_entry_markdown(entry, &feed_name);
        let expanded = Self::expand_tilde(&path);

        self.show_save_popup = false;
        self.save_entry_form.clear();

        if let Err(e) = std::fs::write(&expanded, contents.as_bytes()) {
          self.push_error(
            "Save",
            format!("Failed to write {}: {}", expanded.display(), e),
          );
        }
      }
      KeyCode::Char(c) => {
        self.save_entry_form.insert_char(c);
        self.save_entry_form.error = None;
      }
      _ => {}
    }
  }
}

async fn fetch_and_decode(
  semaphore: Arc<Semaphore>,
  disk: DiskImageCache,
  url: String,
  referer: Option<String>,
) -> Result<DecodedImage, String> {
  let _permit = semaphore
    .acquire()
    .await
    .map_err(|e| format!("Image queue closed: {}", e))?;

  // Inline data: URLs carry their own bytes: no download, no disk cache.
  if url.starts_with("data:") {
    return tokio::task::spawn_blocking(move || decode_image(&decode_data_url(&url)?))
      .await
      .map_err(|e| format!("Image decode task panicked: {}", e))?;
  }

  // Prefer cached bytes; download only on a miss. Disk reads/writes are
  // blocking I/O, so run them off the async runtime like the decode step.
  let cached = {
    let disk = disk.clone();
    let url = url.clone();
    tokio::task::spawn_blocking(move || disk.get(&url))
      .await
      .map_err(|e| format!("Image cache read task panicked: {}", e))?
  };
  let bytes = if let Some(bytes) = cached {
    bytes
  } else {
    let bytes = fetch_image_bytes(&url, referer).await?;
    let disk = disk.clone();
    let put_url = url.clone();
    let put_bytes = bytes.clone();
    let _ = tokio::task::spawn_blocking(move || disk.put(&put_url, &put_bytes)).await;
    bytes
  };

  // Decoding (and downscaling) is CPU-bound; run it off the async runtime so
  // a large image does not stall other feed work on slow hardware.
  let decoded = tokio::task::spawn_blocking(move || decode_image(&bytes))
    .await
    .map_err(|e| format!("Image decode task panicked: {}", e))?;

  if decoded.is_err() {
    // Bad bytes on disk would fail identically forever; drop them so the
    // next attempt re-downloads instead of replaying the same corruption.
    let disk = disk.clone();
    let url = url.clone();
    let _ = tokio::task::spawn_blocking(move || disk.remove(&url)).await;
  }
  decoded
}

async fn fetch_image_bytes(url: &str, referer: Option<String>) -> Result<Vec<u8>, String> {
  let client = feeds::build_client();
  let mut req = client.get(url);
  if let Some(referer) = referer {
    req = req.header(reqwest::header::REFERER, referer);
  }
  req
    .send()
    .await
    .and_then(|resp| resp.error_for_status())
    .map_err(|e| e.to_string())?
    .bytes()
    .await
    .map(|b| b.to_vec())
    .map_err(|e| e.to_string())
}
