use crate::content::markdown::{render_markdown, wrap_line, HeadingInfo, MarkdownStyles, MdBlock};
use crate::feeds::FeedEntry;
use crate::image_cache::DecodedImage;
use crate::theme::Theme;
use ratatui::{
  layout::{Rect, Size},
  prelude::{Alignment, Line, Span, Style, Stylize},
  symbols::border,
  widgets::{
    Block, Borders, Padding, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
    StatefulWidget, Widget,
  },
  Frame,
};
use ratatui_image::{
  picker::Picker,
  sliced::{SignedPosition, SlicedImage, SlicedProtocol},
  Resize,
};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

/// Animation playback settings for [`render_segments`].
#[derive(Clone, Copy)]
struct Playback {
  enabled: bool,
  elapsed: Duration,
}

/// Fixed cell-row height reserved for each image segment.
const IMAGE_RENDER_ROWS: usize = 15;

/// A piece of entry content laid out for the viewport.
#[derive(Debug)]
enum ContentSegment {
  /// Pre-wrapped styled lines; each `Line` is exactly one screen row.
  Lines(Vec<Line<'static>>),
  /// Inline image: fetched asynchronously and stored in the App's image_cache.
  Image { src: String, alt: String },
}

/// Cached segment layout for the entry view.
///
/// Building segments parses the entry's Markdown and lays out tables, so it
/// is done once per (entry, width) and reused across frames — scrolling then
/// costs only the visible-slice clone. The theme is fixed for the lifetime of
/// the process, so it is not part of the key.
#[derive(Default)]
pub struct EntryRenderCache {
  key: u64,
  segments: Vec<ContentSegment>,
  /// Headings found in the entry, cached alongside `segments` (same `key`),
  /// for the table-of-contents popup.
  headings: Vec<HeadingInfo>,
  /// Per-URL sliced image protocols, one slot per frame (a single slot for
  /// still images). Each frame is encoded lazily the first time it is shown,
  /// spreading an animation's encode cost over its first loop. Cleared
  /// whenever `key` changes (a new width invalidates existing slices, since
  /// they're encoded at a fixed target size).
  sliced: HashMap<String, Vec<Option<SlicedProtocol>>>,
  /// Absolute virtual-row position of each heading in `headings`, recomputed
  /// every frame in `render()` (unlike `segments`/`headings`, this depends
  /// on `heights`, which depends on `show_images` — not part of the cache
  /// key, so it can't be cached across frames).
  heading_rows: Vec<usize>,
  /// Index into `headings` of the section currently scrolled into view,
  /// recomputed every frame alongside `heading_rows`.
  current_heading: Option<usize>,
  /// Time until the soonest visible animated image needs its next frame,
  /// recomputed every frame; `None` when nothing on screen is animating.
  next_frame_in: Option<Duration>,
  /// Images in the entry, in document order: (segment index, src, alt).
  /// Cached alongside `segments` (same `key`).
  images: Vec<(usize, String, String)>,
  /// Index into `images` of the image the viewer should open first,
  /// recomputed every frame (see [`pick_visible_image`]).
  first_visible_image: Option<usize>,
}

impl EntryRenderCache {
  pub fn headings(&self) -> &[HeadingInfo] {
    &self.headings
  }

  pub fn heading_rows(&self) -> &[usize] {
    &self.heading_rows
  }

  pub fn current_heading(&self) -> Option<usize> {
    self.current_heading
  }

  pub fn next_frame_in(&self) -> Option<Duration> {
    self.next_frame_in
  }

  /// The entry's images as (src, alt), in document order.
  pub fn images(&self) -> impl ExactSizeIterator<Item = (&str, &str)> {
    self
      .images
      .iter()
      .map(|(_, src, alt)| (src.as_str(), alt.as_str()))
  }

  pub fn first_visible_image(&self) -> Option<usize> {
    self.first_visible_image
  }
}

/// Configuration passed to [`render`] to avoid too many individual parameters.
pub struct EntryViewConfig<'a> {
  pub show_borders: bool,
  pub show_scrollbar: bool,
  pub show_images: bool,
  /// Horizontal padding (columns) applied on each side of entry text.
  pub horizontal_padding: u16,
  /// Maximum content width; `None` means use the full available width.
  pub max_width: Option<u16>,
  pub theme: &'a Theme,
  /// Protocol picker, needed to encode images into sliced protocols.
  pub picker: &'a Picker,
  /// Cache of decoded images keyed by URL.
  pub image_cache: &'a HashMap<String, DecodedImage>,
  /// URLs currently being downloaded/decoded, so the placeholder can show a
  /// distinct "loading" state instead of looking identical to a not-yet-queued image.
  pub image_pending: &'a HashSet<String>,
  /// Cached segment layout, reused while the entry, width and links match.
  pub render_cache: &'a mut EntryRenderCache,
  /// Play animated images. When `false` every image shows its first frame.
  pub animate_images: bool,
  /// Playback clock shared by all animations (time since an arbitrary epoch).
  pub animation_elapsed: Duration,
}

/// Build the full ordered list of content segments for the entry view.
fn build_all_segments(
  feed_title: &str,
  entry: &FeedEntry,
  theme: &Theme,
  content_width: u16,
) -> (Vec<ContentSegment>, Vec<HeadingInfo>) {
  let mut segs = Vec::new();

  // Metadata header (theme-colored, wrapped to the viewport width).
  let mut meta_src: Vec<Line<'static>> = Vec::new();
  meta_src.push(Line::from(format!("Title: {}", entry.title)).fg(theme.meta_title));
  meta_src.push(Line::from(format!("Feed: {}", feed_title)).fg(theme.meta_feed));
  meta_src.push(
    Line::from(format!(
      "Published: {}",
      entry.published.as_deref().unwrap_or("Unknown")
    ))
    .fg(theme.meta_published),
  );
  if !entry.links.is_empty() {
    meta_src.push(Line::from(format!("Link: {}", entry.links[0])).fg(theme.meta_link));
  }
  if let Some(ref url) = entry.media {
    meta_src.push(Line::from(format!("Media: {}", url)).fg(theme.meta_link));
  }
  meta_src.push(Line::from(""));
  let mut meta = Vec::new();
  for line in meta_src {
    meta.extend(wrap_line(line, content_width));
  }
  segs.push(ContentSegment::Lines(meta));

  // Body: render markdown into text/image blocks fitted to the width.
  // Inline links are numbered by their 1-based position in the entry's link
  // list, matching the links popup ('L' keybind).
  let styles = MarkdownStyles::from_theme(theme);
  let link_numbers: HashMap<String, usize> = entry
    .links
    .iter()
    .enumerate()
    .map(|(i, url)| (url.clone(), i + 1))
    .collect();
  let rendered = render_markdown(&entry.text, content_width, &styles, &link_numbers);
  for block in rendered.blocks {
    segs.push(match block {
      MdBlock::Text(lines) => ContentSegment::Lines(lines),
      MdBlock::Image { src, alt } => ContentSegment::Image { src, alt },
    });
  }
  // Metadata always occupies segment 0, so body blocks are offset by one.
  let headings: Vec<HeadingInfo> = rendered
    .headings
    .into_iter()
    .map(|h| HeadingInfo {
      block_index: h.block_index + 1,
      ..h
    })
    .collect();

  // Bottom padding, mirroring the blank line placed after the metadata header.
  segs.push(ContentSegment::Lines(vec![Line::from("")]));

  (segs, headings)
}

/// Pick the image to open in the viewer from `(start_row, height)` of each
/// image: the first one overlapping the viewport, else the next one below
/// it, else the last one above it.
fn pick_visible_image(
  images: impl Iterator<Item = (usize, usize)>,
  scroll: usize,
  visible_height: usize,
) -> Option<usize> {
  let view_end = scroll + visible_height;
  let mut last_above = None;
  for (i, (start, height)) in images.enumerate() {
    if start < view_end && start + height > scroll {
      return Some(i);
    }
    if start >= view_end {
      return Some(i);
    }
    last_above = Some(i);
  }
  last_above
}

/// Return the virtual height of a single segment. All text lines are
/// pre-wrapped to the content width, so heights are exact.
fn seg_height(seg: &ContentSegment, show_images: bool) -> usize {
  match seg {
    ContentSegment::Lines(lines) => lines.len(),
    // 1 blank + alt text + 1 blank when images are off; full reserved rows otherwise.
    ContentSegment::Image { .. } => {
      if show_images {
        IMAGE_RENDER_ROWS
      } else {
        1
      }
    }
  }
}

/// Render visible segments into `area`, respecting the current scroll offset.
#[allow(clippy::too_many_arguments)]
fn render_segments(
  frame: &mut Frame,
  area: Rect,
  segments: &[ContentSegment],
  heights: &[usize],
  scroll: usize,
  theme: &Theme,
  picker: &Picker,
  image_cache: &HashMap<String, DecodedImage>,
  image_pending: &HashSet<String>,
  sliced_cache: &mut HashMap<String, Vec<Option<SlicedProtocol>>>,
  show_images: bool,
  playback: Playback,
) -> Option<Duration> {
  let visible_height = area.height as usize;
  let mut virtual_row = 0usize;
  let mut next_frame_in: Option<Duration> = None;

  for (seg, &height) in segments.iter().zip(heights.iter()) {
    let seg_end = virtual_row + height;

    // Entirely above viewport — skip.
    if seg_end <= scroll {
      virtual_row = seg_end;
      continue;
    }

    // Entirely below viewport — stop.
    let screen_y = virtual_row.saturating_sub(scroll);
    if screen_y >= visible_height {
      break;
    }

    let inner_skip = scroll.saturating_sub(virtual_row);
    let avail = visible_height.saturating_sub(screen_y);
    let render_h = height.saturating_sub(inner_skip).min(avail);

    if render_h == 0 {
      virtual_row = seg_end;
      continue;
    }

    let seg_area = Rect {
      x: area.x,
      y: area.y + screen_y as u16,
      width: area.width,
      height: render_h as u16,
    };

    match seg {
      ContentSegment::Lines(lines) => {
        // Lines are pre-wrapped: clone only the visible slice.
        let start = inner_skip.min(lines.len());
        let end = (inner_skip + render_h).min(lines.len());
        Paragraph::new(lines[start..end].to_vec()).render(seg_area, frame.buffer_mut());
      }
      ContentSegment::Image { src, alt } => {
        let ph = if image_pending.contains(src.as_str()) {
          if alt.is_empty() {
            " [image: loading…] ".to_string()
          } else {
            format!(" [image: loading… {}] ", alt)
          }
        } else if alt.is_empty() {
          " [image] ".to_string()
        } else {
          format!(" [image: {}] ", alt)
        };
        if show_images {
          // Pick the frame to show (always 0 for stills or when animation is
          // off) and build (and cache) its sliced protocol once the image has
          // been decoded. Slices are sized for this render's content width,
          // so they're cleared by the caller whenever that width changes.
          let mut sliced = None;
          if let Some(img) = image_cache.get(src.as_str()) {
            let (index, next) = if playback.enabled {
              img.frame_at(playback.elapsed)
            } else {
              (0, None)
            };
            let frames = img.frame_count();
            if sliced_cache
              .get(src.as_str())
              .is_none_or(|slots| slots.len() != frames)
            {
              sliced_cache.insert(src.clone(), (0..frames).map(|_| None).collect());
            }
            let Some(slots) = sliced_cache.get_mut(src.as_str()) else {
              unreachable!("slots inserted above");
            };
            if slots[index].is_none() {
              let target = Size::new(area.width, IMAGE_RENDER_ROWS as u16);
              slots[index] = SlicedProtocol::new_with_resize(
                picker,
                img.frame(index).clone(),
                target,
                Resize::Fit(None),
              )
              .ok();
            }
            sliced = slots[index].as_ref();
            if sliced.is_some() {
              if let Some(next) = next {
                next_frame_in = Some(next_frame_in.map_or(next, |cur| cur.min(next)));
              }
            }
          }

          if let Some(sliced) = sliced {
            // Position is the image's row offset relative to the viewport
            // top; negative when scrolled past its start. SlicedImage crops
            // to whatever's visible per-protocol instead of requiring the
            // whole image to be in view.
            let y =
              (virtual_row as i64 - scroll as i64).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
            SlicedImage::new(sliced, SignedPosition::from((0, y))).render(area, frame.buffer_mut());
          } else {
            // Not decoded yet — placeholder in the segment's own sub-area.
            Paragraph::new(Line::from(ph).fg(theme.meta_link)).render(seg_area, frame.buffer_mut());
          }
        } else {
          // Images disabled: compact single-line placeholder, no padding.
          Paragraph::new(Line::from(ph).fg(theme.meta_link)).render(seg_area, frame.buffer_mut());
        }
      }
    }

    virtual_row = seg_end;
  }
  next_frame_in
}

/// Fingerprint of everything the segment layout depends on.
fn cache_key(feed_title: &str, entry: &FeedEntry, content_width: u16) -> u64 {
  let mut h = DefaultHasher::new();
  feed_title.hash(&mut h);
  entry.title.hash(&mut h);
  entry.published.hash(&mut h);
  entry.text.hash(&mut h);
  entry.links.hash(&mut h);
  entry.media.hash(&mut h);
  content_width.hash(&mut h);
  h.finish()
}

/// Clamp `area` to `max_width` columns (if set and narrower than `area`),
/// centering the result horizontally within `area`.
fn clamp_content_area(area: Rect, max_width: Option<u16>) -> Rect {
  match max_width {
    Some(max) if area.width > max => {
      let extra = area.width - max;
      Rect {
        x: area.x + extra / 2,
        width: max,
        ..area
      }
    }
    _ => area,
  }
}

/// Render the entry view with scrolling support.
///
/// Returns `max_scroll` for this frame, so the caller can detect when the
/// user has scrolled to the bottom (`*scroll >= max_scroll`) and clamp a
/// scroll position before persisting it.
pub fn render(
  frame: &mut Frame,
  area: Rect,
  feed_title: &str,
  entry: &FeedEntry,
  scroll: &mut usize,
  cfg: &mut EntryViewConfig,
) -> usize {
  let theme = cfg.theme;
  let show_borders = cfg.show_borders;
  let show_scrollbar = cfg.show_scrollbar;

  let title = Span::styled(
    format!(" Shinbun - Articles in feed '{}' ", feed_title),
    theme.title_style(),
  );
  let instructions = Line::from(vec![" Help ".into(), "<?> ".bold()]);

  let outer_block = if show_borders {
    Block::default()
      .title(title)
      .borders(Borders::ALL)
      .border_style(theme.border_style())
      .border_set(border::PLAIN)
  } else {
    Block::default().title(title)
  };

  let inner_area = outer_block.inner(area);

  let star = if entry.starred { "★ " } else { "" };
  let entry_block = if show_borders {
    Block::default()
      .title(Span::styled(
        format!(" Entry  - {}{} ", star, entry.title),
        Style::default().fg(theme.entry_title_bordered),
      ))
      .borders(Borders::ALL)
      .border_style(theme.border_style())
      .padding(Padding::symmetric(cfg.horizontal_padding, 1))
  } else {
    Block::default()
      .title(Span::styled(
        format!(" Entry - {}{}", star, entry.title),
        Style::default().fg(theme.entry_title_plain),
      ))
      .padding(Padding::new(
        cfg.horizontal_padding,
        cfg.horizontal_padding,
        0,
        1,
      ))
  };

  let text_area = clamp_content_area(entry_block.inner(inner_area), cfg.max_width);
  let content_width = text_area.width;
  let visible_height = text_area.height as usize;

  // Build (or reuse) segments and compute layout heights.
  let key = cache_key(feed_title, entry, content_width);
  if cfg.render_cache.key != key || cfg.render_cache.segments.is_empty() {
    let (segs, headings) = build_all_segments(feed_title, entry, theme, content_width);
    cfg.render_cache.segments = segs;
    cfg.render_cache.headings = headings;
    cfg.render_cache.images = cfg
      .render_cache
      .segments
      .iter()
      .enumerate()
      .filter_map(|(i, seg)| match seg {
        ContentSegment::Image { src, alt } => Some((i, src.clone(), alt.clone())),
        ContentSegment::Lines(_) => None,
      })
      .collect();
    cfg.render_cache.key = key;
    cfg.render_cache.sliced.clear();
  }
  let segments: &[ContentSegment] = &cfg.render_cache.segments;

  let show_images = cfg.show_images;
  let heights: Vec<usize> = segments
    .iter()
    .map(|seg| seg_height(seg, show_images))
    .collect();
  let content_length: usize = heights.iter().sum();

  // Absolute virtual-row position of each heading's first line. Recomputed
  // every frame (not cached with segments/headings) since `heights` depends
  // on `show_images`, which is deliberately not part of the cache key.
  let mut running = 0usize;
  let seg_starts: Vec<usize> = heights
    .iter()
    .map(|&h| {
      let start = running;
      running += h;
      start
    })
    .collect();
  cfg.render_cache.heading_rows = cfg
    .render_cache
    .headings
    .iter()
    .map(|h| seg_starts.get(h.block_index).copied().unwrap_or(0) + h.line_offset)
    .collect();

  let max_scroll = content_length.saturating_sub(visible_height);
  *scroll = (*scroll).min(max_scroll);
  let cur_scroll = *scroll;

  // Last heading whose row is at or before the current scroll position —
  // i.e. the section currently in view, for the ToC popup to highlight.
  cfg.render_cache.first_visible_image = pick_visible_image(
    cfg
      .render_cache
      .images
      .iter()
      .map(|(seg, _, _)| (seg_starts[*seg], heights[*seg])),
    cur_scroll,
    visible_height,
  );

  cfg.render_cache.current_heading = {
    let rows = &cfg.render_cache.heading_rows;
    let idx = rows.partition_point(|&r| r <= cur_scroll);
    if idx == 0 {
      None
    } else {
      Some(idx - 1)
    }
  };

  let (first_visible, last_visible) = if content_length == 0 || visible_height == 0 {
    (0, 0)
  } else {
    let first = cur_scroll;
    let last =
      (cur_scroll + visible_height.saturating_sub(1)).min(content_length.saturating_sub(1));
    (first + 1, last + 1)
  };

  let line_info = format!(
    " Lines: {}–{} / {} ",
    first_visible, last_visible, content_length
  );

  // Render outer and entry blocks.
  outer_block
    .title_bottom(
      Line::styled(line_info, Style::default().fg(theme.line_info)).alignment(Alignment::Left),
    )
    .title_bottom(instructions.alignment(Alignment::Right))
    .render(area, frame.buffer_mut());
  entry_block.render(inner_area, frame.buffer_mut());

  // Render content segments.
  cfg.render_cache.next_frame_in = render_segments(
    frame,
    text_area,
    segments,
    &heights,
    cur_scroll,
    theme,
    cfg.picker,
    cfg.image_cache,
    cfg.image_pending,
    &mut cfg.render_cache.sliced,
    show_images,
    Playback {
      enabled: cfg.animate_images,
      elapsed: cfg.animation_elapsed,
    },
  );

  // Scrollbar.
  if content_length > visible_height && show_scrollbar {
    let scrollbar_area = Rect {
      x: inner_area.x + inner_area.width.saturating_sub(1),
      y: inner_area.y + 1,
      width: 1,
      height: inner_area.height.saturating_sub(2),
    };

    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
      .begin_symbol(Some("▲"))
      .end_symbol(Some("▼"));

    let mut scrollbar_state = ScrollbarState::new(max_scroll + 1).position(cur_scroll);
    scrollbar.render(scrollbar_area, frame.buffer_mut(), &mut scrollbar_state);
  }

  max_scroll
}

#[cfg(test)]
mod tests {
  use super::*;

  fn test_theme() -> Theme {
    Theme::default()
  }

  fn make_entry(text: &str, links: Vec<String>) -> FeedEntry {
    FeedEntry {
      title: "Test Entry".to_string(),
      published: Some("2024-01-15".to_string()),
      text: text.to_string(),
      links,
      media: None,
      feed_title: None,
      feed_url: None,
      read: false,
      scroll_position: 0,
      starred: false,
    }
  }

  #[test]
  fn test_build_all_segments_metadata() {
    let entry = make_entry(
      "Entry body text",
      vec!["https://example.com/post".to_string()],
    );

    let (segs, _headings) = build_all_segments("My Feed", &entry, &test_theme(), 80);
    // First segment should be the metadata lines
    assert!(matches!(&segs[0], ContentSegment::Lines(_)));
    if let ContentSegment::Lines(lines) = &segs[0] {
      let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
      assert!(text.iter().any(|l| l.contains("Test Entry")));
      assert!(text.iter().any(|l| l.contains("My Feed")));
      assert!(text.iter().any(|l| l.contains("2024-01-15")));
    }
  }

  #[test]
  fn test_build_all_segments_image_and_table() {
    let entry = make_entry(
      "Before\n\n![alt text](https://example.com/img.png)\n\n| a | b |\n| --- | --- |\n| 1 | 2 |",
      vec![],
    );

    let (segs, _headings) = build_all_segments("Feed", &entry, &test_theme(), 80);
    assert!(segs.iter().any(
      |s| matches!(s, ContentSegment::Image { src, alt } if src == "https://example.com/img.png" && alt == "alt text")
    ));
    // Table lines are laid out with column separators.
    let all: String = segs
      .iter()
      .filter_map(|s| match s {
        ContentSegment::Lines(lines) => Some(
          lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
        ),
        _ => None,
      })
      .collect::<Vec<_>>()
      .join("\n");
    assert!(all.contains("─┼─"), "missing table separator in:\n{all}");
  }

  #[test]
  fn test_build_all_segments_exact_heights() {
    // A long single-line paragraph must be pre-wrapped: every line fits.
    let long = "word ".repeat(60);
    let entry = make_entry(&long, vec![]);
    let (segs, _headings) = build_all_segments("Feed", &entry, &test_theme(), 40);
    for seg in &segs {
      if let ContentSegment::Lines(lines) = seg {
        for line in lines {
          assert!(line.width() <= 40, "line too wide: {:?}", line.to_string());
        }
      }
    }
  }

  #[test]
  fn test_no_footer_links_section() {
    // Links are not repeated below the body — the links popup ('L') covers
    // them; inline [n] markers reference its numbering.
    let entry = make_entry(
      "Content",
      vec![
        "https://example.com/main".to_string(),
        "https://example.com/ref1".to_string(),
      ],
    );

    let (segs, _headings) = build_all_segments("Feed", &entry, &test_theme(), 80);
    for seg in &segs {
      if let ContentSegment::Lines(lines) = seg {
        for line in lines {
          assert!(!line.to_string().contains("Links:"));
        }
      }
    }
  }

  #[test]
  fn test_metadata_lines_keep_line_style() {
    let entry = make_entry("body", vec!["https://example.com/post".to_string()]);
    let (segs, _headings) = build_all_segments("Feed", &entry, &test_theme(), 80);
    let ContentSegment::Lines(lines) = &segs[0] else {
      panic!("expected metadata lines")
    };
    let theme = test_theme();
    let title_line = lines
      .iter()
      .find(|l| l.to_string().starts_with("Title:"))
      .unwrap();
    assert_eq!(title_line.style.fg, Some(theme.meta_title));
    let link_line = lines
      .iter()
      .find(|l| l.to_string().starts_with("Link:"))
      .unwrap();
    assert_eq!(link_line.style.fg, Some(theme.meta_link));
  }

  #[test]
  fn test_inline_links_numbered_to_match_popup() {
    let entry = make_entry(
      "See [the reference](https://example.com/ref1) for details.",
      vec![
        "https://example.com/main".to_string(),
        "https://example.com/ref1".to_string(),
      ],
    );

    let (segs, _headings) = build_all_segments("Feed", &entry, &test_theme(), 80);
    let all: String = segs
      .iter()
      .filter_map(|s| match s {
        ContentSegment::Lines(lines) => Some(
          lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
        ),
        _ => None,
      })
      .collect::<Vec<_>>()
      .join("\n");
    assert!(
      all.contains("the reference[2]"),
      "inline number missing in:\n{all}"
    );
  }

  #[test]
  fn test_cache_key_changes_with_content_and_width() {
    let entry_a = make_entry("body a", vec![]);
    let entry_b = make_entry("body b", vec![]);
    let k1 = cache_key("Feed", &entry_a, 80);
    assert_eq!(k1, cache_key("Feed", &entry_a, 80));
    assert_ne!(k1, cache_key("Feed", &entry_b, 80));
    assert_ne!(k1, cache_key("Feed", &entry_a, 60));
    assert_ne!(k1, cache_key("Other", &entry_a, 80));
  }

  #[test]
  fn test_clamp_content_area_no_cap_returns_unchanged() {
    let area = Rect::new(0, 0, 120, 40);
    assert_eq!(clamp_content_area(area, None), area);
  }

  #[test]
  fn test_clamp_content_area_narrower_than_max_returns_unchanged() {
    let area = Rect::new(0, 0, 60, 40);
    assert_eq!(clamp_content_area(area, Some(80)), area);
  }

  #[test]
  fn test_clamp_content_area_caps_and_centers() {
    let area = Rect::new(10, 0, 120, 40);
    let clamped = clamp_content_area(area, Some(80));
    assert_eq!(clamped.width, 80);
    assert_eq!(clamped.x, 10 + (120 - 80) / 2);
    assert_eq!(clamped.height, area.height);
    assert_eq!(clamped.y, area.y);
  }

  #[test]
  fn test_body_has_trailing_blank_line() {
    let entry = make_entry("body", vec![]);
    let (segs, _headings) = build_all_segments("Feed", &entry, &test_theme(), 80);
    let ContentSegment::Lines(lines) = segs.last().expect("expected a trailing segment") else {
      panic!("expected trailing blank-line segment")
    };
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].to_string(), "");
  }

  #[test]
  fn test_pending_image_shows_loading_placeholder() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let entry = make_entry("![alt text](https://example.com/img.png)", vec![]);
    let theme = test_theme();
    let picker = Picker::halfblocks();
    let image_cache = HashMap::new();
    let mut image_pending = HashSet::new();
    image_pending.insert("https://example.com/img.png".to_string());
    let mut render_cache = EntryRenderCache::default();
    let mut scroll = 0usize;

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
      .draw(|frame| {
        render(
          frame,
          frame.area(),
          "Feed",
          &entry,
          &mut scroll,
          &mut EntryViewConfig {
            show_borders: false,
            show_scrollbar: false,
            show_images: true,
            horizontal_padding: 0,
            max_width: None,
            theme: &theme,
            picker: &picker,
            image_cache: &image_cache,
            image_pending: &image_pending,
            render_cache: &mut render_cache,
            animate_images: true,
            animation_elapsed: Duration::ZERO,
          },
        );
      })
      .unwrap();

    let content =
      terminal
        .backend()
        .buffer()
        .content
        .iter()
        .fold(String::new(), |mut acc, cell| {
          acc.push_str(cell.symbol());
          acc
        });
    assert!(
      content.contains("loading"),
      "expected loading placeholder in:\n{content}"
    );
  }

  /// Render an entry holding one animated image; returns the reported
  /// time until the next frame.
  fn render_animated(animate: bool, elapsed: Duration) -> Option<Duration> {
    use crate::image_cache::AnimFrame;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let url = "https://example.com/anim.gif";
    let entry = make_entry(&format!("![anim]({})", url), vec![]);
    let theme = test_theme();
    let picker = Picker::halfblocks();
    let frame = |ms| AnimFrame {
      image: image::DynamicImage::new_rgba8(8, 8),
      delay: Duration::from_millis(ms),
    };
    let mut image_cache = HashMap::new();
    image_cache.insert(
      url.to_string(),
      DecodedImage::Animated(vec![frame(100), frame(100)]),
    );
    let image_pending = HashSet::new();
    let mut render_cache = EntryRenderCache::default();
    let mut scroll = 0usize;

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
      .draw(|f| {
        render(
          f,
          f.area(),
          "Feed",
          &entry,
          &mut scroll,
          &mut EntryViewConfig {
            show_borders: false,
            show_scrollbar: false,
            show_images: true,
            horizontal_padding: 0,
            max_width: None,
            theme: &theme,
            picker: &picker,
            image_cache: &image_cache,
            image_pending: &image_pending,
            render_cache: &mut render_cache,
            animate_images: animate,
            animation_elapsed: elapsed,
          },
        );
      })
      .unwrap();
    render_cache.next_frame_in()
  }

  #[test]
  fn pick_visible_image_prefers_on_screen_then_below_then_above() {
    // Images at rows 0..15, 40..55, 100..115.
    let imgs = || [(0, 15), (40, 15), (100, 15)].into_iter();
    assert_eq!(pick_visible_image(imgs(), 0, 20), Some(0));
    assert_eq!(pick_visible_image(imgs(), 10, 20), Some(0));
    assert_eq!(pick_visible_image(imgs(), 20, 30), Some(1));
    assert_eq!(pick_visible_image(imgs(), 60, 20), Some(2));
    assert_eq!(pick_visible_image(imgs(), 200, 20), Some(2));
    assert_eq!(pick_visible_image(std::iter::empty(), 0, 20), None);
  }

  #[test]
  fn visible_animation_schedules_next_frame() {
    assert_eq!(
      render_animated(true, Duration::from_millis(130)),
      Some(Duration::from_millis(70))
    );
  }

  #[test]
  fn disabled_animation_schedules_nothing() {
    assert_eq!(render_animated(false, Duration::from_millis(130)), None);
  }
}
