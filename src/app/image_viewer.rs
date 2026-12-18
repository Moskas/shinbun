//! Full-screen image viewer and image list popup: state, zoom/pan math, key
//! handling and actions (open externally, yank).

use super::types::{AppState, FeedUpdate};
use super::App;
use crate::image_cache::{decode_data_url, rasterize_svg, DecodedImage};
use crate::views::image_viewer::ViewerContent;
use crate::views::images_view::ImageListItem;
use crossterm::event::{KeyCode, KeyEvent};
use image::DynamicImage;
use ratatui::{layout::Rect, Frame};
use ratatui_image::protocol::Protocol;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

/// Zoom levels the viewer steps through; 1.0 fits the image to the screen.
pub const ZOOM_STEPS: [f32; 7] = [1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0];

/// Pan distance per keypress, as a fraction of the visible region.
const PAN_FRACTION: f32 = 0.15;

/// A sharp re-rasterization of an SVG for one view size, as requested by the
/// viewer and produced off-thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharpRequest {
  pub src: String,
  pub width: u32,
  pub height: u32,
}

/// Everything a cached viewer protocol depends on.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewKey {
  pub src: String,
  pub zoom_step: usize,
  pub center: (f32, f32),
  pub area: ratatui::layout::Rect,
  pub sharp: bool,
}

pub struct ImageViewer {
  /// Index into the entry's image list.
  pub index: usize,
  pub zoom_step: usize,
  /// Normalized center of the visible region, kept inside the image.
  pub center: (f32, f32),
  /// Encoded protocols (one slot per frame) for `key`.
  pub protocols: Vec<Option<Protocol>>,
  pub key: Option<ViewKey>,
  /// Sharp SVG raster and the request it answers.
  pub sharp: Option<(SharpRequest, DynamicImage)>,
  /// Raster the view would like, set while rendering.
  pub want_sharp: Option<SharpRequest>,
  /// Raster currently being produced, so it is requested only once.
  pub pending_sharp: Option<SharpRequest>,
}

impl ImageViewer {
  pub fn new(index: usize) -> Self {
    Self {
      index,
      zoom_step: 0,
      center: (0.5, 0.5),
      protocols: Vec::new(),
      key: None,
      sharp: None,
      want_sharp: None,
      pending_sharp: None,
    }
  }

  pub fn zoom(&self) -> f32 {
    ZOOM_STEPS[self.zoom_step]
  }

  pub fn zoom_in(&mut self) {
    self.zoom_step = (self.zoom_step + 1).min(ZOOM_STEPS.len() - 1);
    self.center = clamp_center(self.zoom(), self.center);
  }

  pub fn zoom_out(&mut self) {
    self.zoom_step = self.zoom_step.saturating_sub(1);
    self.center = clamp_center(self.zoom(), self.center);
  }

  pub fn reset_view(&mut self) {
    self.zoom_step = 0;
    self.center = (0.5, 0.5);
  }

  /// Move the view by `dx`/`dy` steps of [`PAN_FRACTION`] of the visible
  /// region; a no-op at zoom 1, where the whole image is visible.
  pub fn pan(&mut self, dx: f32, dy: f32) {
    let step = PAN_FRACTION / self.zoom();
    self.center = clamp_center(
      self.zoom(),
      (self.center.0 + dx * step, self.center.1 + dy * step),
    );
  }

  /// Switch to another image, resetting the view.
  pub fn select(&mut self, index: usize) {
    self.index = index;
    self.reset_view();
  }
}

/// Keep the visible region (`1/zoom` of each dimension around `center`)
/// inside the image.
pub fn clamp_center(zoom: f32, center: (f32, f32)) -> (f32, f32) {
  let half = 0.5 / zoom;
  let clamp = |c: f32| c.clamp(half, 1.0 - half);
  (clamp(center.0), clamp(center.1))
}

/// Pixel rectangle `(x, y, w, h)` of a `width` x `height` image visible at
/// `zoom` around the normalized `center`.
pub fn view_rect(width: u32, height: u32, zoom: f32, center: (f32, f32)) -> (u32, u32, u32, u32) {
  let center = clamp_center(zoom, center);
  let vw = ((width as f32 / zoom).round() as u32).clamp(1, width.max(1));
  let vh = ((height as f32 / zoom).round() as u32).clamp(1, height.max(1));
  let x = ((center.0 * width as f32 - vw as f32 / 2.0).round().max(0.0) as u32).min(width - vw);
  let y = ((center.1 * height as f32 - vh as f32 / 2.0)
    .round()
    .max(0.0) as u32)
    .min(height - vh);
  (x, y, vw, vh)
}

/// The source of an entry image for the image list: its URL, or for inline
/// `data:` images a short description such as `inline SVG (12 KB)`.
pub fn describe_src(src: &str) -> String {
  let Some(rest) = src.strip_prefix("data:") else {
    return src.to_string();
  };
  let mime = rest.split([';', ',']).next().unwrap_or("");
  let kind = match mime {
    "image/svg+xml" => "SVG".to_string(),
    m => m.trim_start_matches("image/").to_uppercase(),
  };
  let bytes = decode_data_url(src).map(|b| b.len()).unwrap_or(0);
  format!("inline {} ({} KB)", kind, bytes.div_ceil(1024))
}

/// File extension for an image MIME type.
fn mime_extension(mime: &str) -> &'static str {
  match mime {
    "image/svg+xml" => "svg",
    "image/gif" => "gif",
    "image/png" => "png",
    "image/jpeg" | "image/jpg" => "jpg",
    "image/webp" => "webp",
    _ => "img",
  }
}

impl App {
  /// Draw the full-screen viewer for the current entry and schedule its next
  /// animation frame and any sharp SVG raster it needs.
  pub(super) fn render_image_viewer(&mut self, frame: &mut Frame, area: Rect) {
    let images = self.entry_images();
    if images.is_empty() {
      self.image_viewer = None;
      return;
    }
    let Some(viewer) = self.image_viewer.as_mut() else {
      return;
    };
    viewer.index = viewer.index.min(images.len() - 1);
    let (src, alt) = &images[viewer.index];
    let content = ViewerContent {
      src,
      alt,
      position: (viewer.index, images.len()),
      image: self.image_cache.get(src),
      pending: self.image_pending.contains(src),
      error: self.image_errors.get(src).map(String::as_str),
      animate: self.ui_config.animate_images,
      elapsed: self.animation_epoch.elapsed(),
    };
    let next =
      crate::views::image_viewer::render(frame, area, viewer, content, &self.picker, &self.theme);
    self.next_animation_frame = next.map(|wait| Instant::now() + wait);
    self.request_sharp_raster();
  }

  /// Rows for the image list popup.
  pub(super) fn image_list_items(&self) -> Vec<ImageListItem> {
    self
      .entry_render_cache
      .images()
      .map(|(src, alt)| {
        let label = if !alt.is_empty() {
          alt.to_string()
        } else if src.starts_with("data:") {
          describe_src(src)
        } else {
          src
            .split(['?', '#'])
            .next()
            .and_then(|p| p.rsplit('/').find(|s| !s.is_empty()))
            .unwrap_or(src)
            .to_string()
        };
        let status = if self.image_pending.contains(src) {
          "loading".to_string()
        } else if self.image_errors.contains_key(src) {
          "failed".to_string()
        } else {
          match self.image_cache.get(src) {
            Some(DecodedImage::Vector { .. }) => "SVG".to_string(),
            Some(DecodedImage::Animated(frames)) => format!("animated, {} frames", frames.len()),
            Some(DecodedImage::Still(img)) => format!("{}x{}", img.width(), img.height()),
            None => String::new(),
          }
        };
        ImageListItem { label, status }
      })
      .collect()
  }

  /// The current entry's images as owned (src, alt) pairs.
  pub(super) fn entry_images(&self) -> Vec<(String, String)> {
    self
      .entry_render_cache
      .images()
      .map(|(s, a)| (s.to_string(), a.to_string()))
      .collect()
  }

  /// Open the viewer on image `index` of the current entry (or the image in
  /// view when `None`), queueing its fetch if needed.
  pub(super) fn open_image_viewer(&mut self, index: Option<usize>) {
    if self.state != AppState::ViewingEntry {
      return;
    }
    let count = self.entry_render_cache.images().len();
    let Some(index) = index.or(self.entry_render_cache.first_visible_image()) else {
      return;
    };
    if index >= count {
      return;
    }
    self.show_images_popup = false;
    self.image_viewer = Some(ImageViewer::new(index));
    self.queue_viewer_image();
  }

  pub(super) fn close_image_viewer(&mut self) {
    self.image_viewer = None;
  }

  /// Fetch the viewer's current image even when inline images are disabled.
  fn queue_viewer_image(&mut self) {
    let Some(viewer) = &self.image_viewer else {
      return;
    };
    let Some((src, _)) = self.entry_render_cache.images().nth(viewer.index) else {
      return;
    };
    let src = src.to_string();
    self.queue_image_urls(vec![src]);
  }

  /// Keys while the viewer is open. Always consumes the key.
  pub(super) fn handle_image_viewer_key(&mut self, key: KeyEvent) {
    let count = self.entry_render_cache.images().len();
    let Some(viewer) = self.image_viewer.as_mut() else {
      return;
    };
    match key.code {
      KeyCode::Esc | KeyCode::Char('z') | KeyCode::Char('q') => {
        self.close_image_viewer();
      }
      KeyCode::Char('n') | KeyCode::Right | KeyCode::Tab if count > 0 => {
        viewer.select((viewer.index + 1) % count);
        self.queue_viewer_image();
      }
      KeyCode::Char('p') | KeyCode::Left | KeyCode::BackTab if count > 0 => {
        viewer.select((viewer.index + count - 1) % count);
        self.queue_viewer_image();
      }
      KeyCode::Char('+') | KeyCode::Char('=') => viewer.zoom_in(),
      KeyCode::Char('-') => viewer.zoom_out(),
      KeyCode::Char('0') => viewer.reset_view(),
      KeyCode::Char('h') => viewer.pan(-1.0, 0.0),
      KeyCode::Char('l') => viewer.pan(1.0, 0.0),
      KeyCode::Char('k') | KeyCode::Up => viewer.pan(0.0, -1.0),
      KeyCode::Char('j') | KeyCode::Down => viewer.pan(0.0, 1.0),
      KeyCode::Char('o') | KeyCode::Char('O') => {
        let index = viewer.index;
        self.open_image_externally(index);
      }
      _ => {}
    }
  }

  /// Keys while the image list popup is open. Always consumes the key.
  pub(super) fn handle_images_popup_key(&mut self, key: KeyEvent) {
    match key.code {
      KeyCode::Esc | KeyCode::Char('Z') => {
        self.show_images_popup = false;
        self.images_scroll = 0;
        self.images_selected = 0;
      }
      KeyCode::Down | KeyCode::Char('j') => {
        self.images_selected = self.images_selected.saturating_add(1);
      }
      KeyCode::Up | KeyCode::Char('k') => {
        self.images_selected = self.images_selected.saturating_sub(1);
      }
      KeyCode::Home | KeyCode::Char('g') => {
        self.images_selected = 0;
        self.images_scroll = 0;
      }
      KeyCode::End | KeyCode::Char('G') => self.images_selected = usize::MAX,
      KeyCode::Enter | KeyCode::Char('o') | KeyCode::Char('O') => {
        self.open_image_externally(self.selected_image_index());
      }
      KeyCode::Char('z') => self.open_image_viewer(Some(self.selected_image_index())),
      KeyCode::Char('y') => self.yank_image_url(self.selected_image_index()),
      _ => {}
    }
  }

  fn selected_image_index(&self) -> usize {
    let count = self.entry_render_cache.images().len();
    self.images_selected.min(count.saturating_sub(1))
  }

  /// Open image `index` of the current entry in the browser (or the
  /// configured `browser` command). Inline `data:` images are written to the
  /// image cache directory first: browsers refuse to open data: URLs passed
  /// to them as a top-level page.
  pub(super) fn open_image_externally(&mut self, index: usize) {
    let Some((src, _)) = self.entry_render_cache.images().nth(index) else {
      return;
    };
    let src = src.to_string();
    let target = if let Some(rest) = src.strip_prefix("data:") {
      let mime = rest.split([';', ',']).next().unwrap_or("");
      let mut h = DefaultHasher::new();
      src.hash(&mut h);
      let name = format!("inline-{:016x}.{}", h.finish(), mime_extension(mime));
      match decode_data_url(&src).and_then(|bytes| self.image_disk_cache.export(&name, &bytes)) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(e) => {
          self.push_error("Image", format!("Failed to save inline image: {}", e));
          return;
        }
      }
    } else {
      src
    };
    let result = if let Some(ref cmd) = self.general_config.browser {
      Self::spawn_cmd(cmd, &target)
    } else {
      open::that(&target).map_err(|e| format!("Failed to open image: {}", e))
    };
    if let Err(e) = result {
      self.push_error("Browser", e);
    }
  }

  fn yank_image_url(&mut self, index: usize) {
    let Some((src, _)) = self.entry_render_cache.images().nth(index) else {
      return;
    };
    if src.starts_with("data:") {
      self.push_error("Clipboard", "Inline image has no URL to copy");
      return;
    }
    let src = src.to_string();
    if let Err(e) = Self::copy_to_clipboard(&src) {
      self.push_error("Clipboard", format!("Failed to copy image URL: {}", e));
    }
  }

  /// Start a sharp SVG re-rasterization the viewer asked for during the last
  /// render, unless it is already available or in progress.
  pub(super) fn request_sharp_raster(&mut self) {
    let Some(viewer) = self.image_viewer.as_mut() else {
      return;
    };
    let Some(want) = viewer.want_sharp.take() else {
      return;
    };
    let have = viewer.sharp.as_ref().map(|(r, _)| r);
    if have == Some(&want) || viewer.pending_sharp.as_ref() == Some(&want) {
      return;
    }
    let Some(DecodedImage::Vector { source, .. }) = self.image_cache.get(&want.src) else {
      return;
    };
    viewer.pending_sharp = Some(want.clone());
    let source = source.clone();
    let tx = self.feed_tx.clone();
    tokio::task::spawn_blocking(move || {
      if let Ok(image) = rasterize_svg(&source, want.width, want.height) {
        let _ = tx.send(FeedUpdate::ViewerRaster {
          request: want,
          image,
        });
      }
    });
  }

  /// A sharp raster finished: keep it if the viewer still wants it.
  pub(super) fn handle_viewer_raster(&mut self, request: SharpRequest, image: DynamicImage) {
    let Some(viewer) = self.image_viewer.as_mut() else {
      return;
    };
    if viewer.pending_sharp.as_ref() == Some(&request) {
      viewer.pending_sharp = None;
    }
    viewer.sharp = Some((request, image));
    viewer.key = None;
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn view_rect_fit_shows_whole_image() {
    assert_eq!(view_rect(800, 600, 1.0, (0.5, 0.5)), (0, 0, 800, 600));
    // The center is irrelevant at zoom 1.
    assert_eq!(view_rect(800, 600, 1.0, (0.0, 1.0)), (0, 0, 800, 600));
  }

  #[test]
  fn view_rect_zoom_crops_around_center() {
    assert_eq!(view_rect(800, 600, 2.0, (0.5, 0.5)), (200, 150, 400, 300));
    // Clamped at the edges.
    assert_eq!(view_rect(800, 600, 2.0, (0.0, 0.0)), (0, 0, 400, 300));
    assert_eq!(view_rect(800, 600, 2.0, (1.0, 1.0)), (400, 300, 400, 300));
  }

  #[test]
  fn pan_stops_at_borders_and_does_nothing_when_fit() {
    let mut v = ImageViewer::new(0);
    v.pan(1.0, 0.0);
    assert_eq!(v.center, (0.5, 0.5));
    v.zoom_in();
    v.zoom_in(); // 2x
    for _ in 0..20 {
      v.pan(1.0, -1.0);
    }
    assert_eq!(v.center, (0.75, 0.25));
    v.zoom_out();
    v.zoom_out();
    assert_eq!(v.center, (0.5, 0.5));
  }

  #[test]
  fn zoom_is_bounded() {
    let mut v = ImageViewer::new(0);
    v.zoom_out();
    assert_eq!(v.zoom(), 1.0);
    for _ in 0..20 {
      v.zoom_in();
    }
    assert_eq!(v.zoom(), 8.0);
    v.reset_view();
    assert_eq!(v.zoom(), 1.0);
  }

  #[test]
  fn describe_src_summarizes_inline_images() {
    assert_eq!(describe_src("https://e.com/a.svg"), "https://e.com/a.svg");
    assert_eq!(
      describe_src("data:image/svg+xml;base64,PHN2Zy8+"),
      "inline SVG (1 KB)"
    );
    assert_eq!(
      describe_src("data:image/gif;base64,R0lGODlh"),
      "inline GIF (1 KB)"
    );
  }
}
