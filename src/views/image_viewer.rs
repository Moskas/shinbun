//! Full-screen image viewer: draws the selected entry image fitted to the
//! whole terminal, cropped to the current zoom/pan region.

use crate::app::image_viewer::{view_rect, ImageViewer, SharpRequest, ViewKey};
use crate::image_cache::{DecodedImage, MAX_IMAGE_DIMENSION};
use crate::theme::Theme;
use ratatui::{
  layout::Size,
  prelude::*,
  symbols::border,
  widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap},
};
use ratatui_image::{picker::Picker, FilterType, Image, Resize};
use std::time::Duration;

/// What the viewer shows besides its own state.
pub struct ViewerContent<'a> {
  pub src: &'a str,
  pub alt: &'a str,
  /// 0-based index and total number of images in the entry.
  pub position: (usize, usize),
  pub image: Option<&'a DecodedImage>,
  pub pending: bool,
  pub error: Option<&'a str>,
  pub animate: bool,
  pub elapsed: Duration,
}

/// Render the viewer over `area`. Returns the time until the next animation
/// frame is due, if the image is animated.
pub fn render(
  frame: &mut Frame,
  area: Rect,
  viewer: &mut ImageViewer,
  content: ViewerContent,
  picker: &Picker,
  theme: &Theme,
) -> Option<Duration> {
  Clear.render(area, frame.buffer_mut());

  let name = if content.alt.is_empty() {
    crate::app::image_viewer::describe_src(content.src)
  } else {
    content.alt.to_string()
  };
  let title = format!(
    " Image {}/{} · {} · {}% ",
    content.position.0 + 1,
    content.position.1,
    name,
    (viewer.zoom() * 100.0).round()
  );
  let block = Block::default()
    .title(Span::styled(title, theme.title_style()))
    .title_bottom(Span::styled(
      " <Esc/z> close  <n/p> next/prev  <+/-> zoom  <hjkl> pan  <0> fit  <o> open ",
      Style::default().fg(Color::Gray),
    ))
    .borders(Borders::ALL)
    .border_style(theme.border_style())
    .border_set(border::PLAIN);
  let inner = block.inner(area);
  block.render(area, frame.buffer_mut());

  let Some(image) = content.image else {
    let msg = match (content.error, content.pending) {
      (Some(e), _) => format!("Failed to load image: {}", e),
      (None, true) => "loading…".to_string(),
      (None, false) => "Image not loaded".to_string(),
    };
    let y = inner.y + inner.height / 2;
    Paragraph::new(msg)
      .alignment(Alignment::Center)
      .wrap(Wrap { trim: true })
      .style(Style::default().fg(theme.meta_link))
      .render(
        Rect {
          y,
          height: inner.height.saturating_sub(inner.height / 2),
          ..inner
        },
        frame.buffer_mut(),
      );
    return None;
  };

  // SVGs: ask for a raster matching the zoomed view in screen pixels, so
  // text stays sharp; until it arrives the inline raster is upscaled.
  let font = picker.font_size();
  let mut using_sharp = false;
  if let DecodedImage::Vector { .. } = image {
    let px = |cells: u16, cell: u16, zoom: f32| {
      ((cells as f32 * cell as f32 * zoom) as u32).clamp(1, MAX_IMAGE_DIMENSION)
    };
    viewer.want_sharp = Some(SharpRequest {
      src: content.src.to_string(),
      width: px(inner.width, font.width, viewer.zoom()),
      height: px(inner.height, font.height, viewer.zoom()),
    });
    using_sharp = viewer
      .sharp
      .as_ref()
      .is_some_and(|(req, _)| req.src == content.src);
  }

  let (index, next) = if content.animate {
    image.frame_at(content.elapsed)
  } else {
    (0, None)
  };

  let key = ViewKey {
    src: content.src.to_string(),
    zoom_step: viewer.zoom_step,
    center: viewer.center,
    area: inner,
    sharp: using_sharp,
  };
  if viewer.key.as_ref() != Some(&key) || viewer.protocols.len() != image.frame_count() {
    viewer.protocols = (0..image.frame_count()).map(|_| None).collect();
    viewer.key = Some(key);
  }

  if viewer.protocols[index].is_none() {
    let source = match (&viewer.sharp, using_sharp) {
      (Some((_, sharp)), true) => sharp,
      _ => image.frame(index),
    };
    let (x, y, w, h) = view_rect(
      source.width(),
      source.height(),
      viewer.zoom(),
      viewer.center,
    );
    let crop = source.crop_imm(x, y, w, h);
    viewer.protocols[index] = picker
      .new_protocol(
        crop,
        Size::new(inner.width, inner.height),
        Resize::Scale(Some(FilterType::Triangle)),
      )
      .ok();
  }

  if let Some(protocol) = &viewer.protocols[index] {
    let size = protocol.size();
    let w = size.width.min(inner.width);
    let h = size.height.min(inner.height);
    let rect = Rect {
      x: inner.x + (inner.width - w) / 2,
      y: inner.y + (inner.height - h) / 2,
      width: w,
      height: h,
    };
    Image::new(protocol).render(rect, frame.buffer_mut());
  }
  next
}
