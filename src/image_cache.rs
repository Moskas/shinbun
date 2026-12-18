//! On-disk and in-memory caching for entry images.
//!
//! The terminal renders images heavily downscaled to fit the viewport, so
//! keeping full-resolution decoded buffers in memory is wasteful on large
//! images and slow hardware. Images are therefore:
//!
//!   * stored on disk as the raw fetched bytes (keyed by a hash of the URL),
//!     so a re-run never re-downloads them, and
//!   * decoded and downscaled to at most [`MAX_IMAGE_DIMENSION`] pixels per
//!     side before being handed to the UI, bounding the memory cost of the
//!     in-memory cache.
//!
//! Decoding happens off the async runtime (see `app::actions`), and failures
//! are non-fatal: an unreadable or missing file simply falls back to a fresh
//! download.
//!
//! The disk cache has no size cap or eviction policy — it grows for as long
//! as new images are viewed. It's a plain directory of files, so it can be
//! cleared manually if it grows too large.

use image::DynamicImage;
use resvg::usvg;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

/// Largest allowed width or height for a decoded image held in memory.
/// Terminals never need more than a couple thousand pixels per side, so this
/// caps the resident memory of the image cache without visible quality loss.
pub const MAX_IMAGE_DIMENSION: u32 = 4096;

/// Bounded on-disk cache of raw image bytes keyed by a hash of the source URL.
#[derive(Clone, Debug)]
pub struct DiskImageCache {
  dir: PathBuf,
}

impl DiskImageCache {
  pub fn new(dir: PathBuf) -> Self {
    Self { dir }
  }

  /// Read previously fetched bytes for `url`, if present.
  pub fn get(&self, url: &str) -> Option<Vec<u8>> {
    fs::read(self.path_for(url)).ok()
  }

  /// Write `bytes` for `url` to disk. Failures are ignored; the caller falls
  /// back to re-downloading next time.
  pub fn put(&self, url: &str, bytes: &[u8]) {
    if let Err(e) =
      fs::create_dir_all(&self.dir).and_then(|()| fs::write(self.path_for(url), bytes))
    {
      eprintln!("shinbun: failed to cache image {}: {}", url, e);
    }
  }

  /// Write `bytes` under `name` in the cache directory (for handing an
  /// inline image to an external program) and return the file path.
  pub fn export(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let path = self.dir.join(name);
    fs::create_dir_all(&self.dir)
      .and_then(|()| fs::write(&path, bytes))
      .map_err(|e| format!("{}: {}", path.display(), e))?;
    Ok(path)
  }

  /// Delete cached bytes for `url`, if present. Used to drop entries that
  /// fail to decode so they don't fail identically forever; a missing file
  /// is not an error.
  pub fn remove(&self, url: &str) {
    let _ = fs::remove_file(self.path_for(url));
  }

  /// Cache files are named by a 64-bit hash of the URL rather than the URL
  /// itself, so two different URLs that collide would silently share a
  /// cache entry. `DefaultHasher` isn't collision-resistant, but the risk is
  /// negligible at the scale of one user's feed images.
  fn path_for(&self, url: &str) -> PathBuf {
    let mut h = DefaultHasher::new();
    url.hash(&mut h);
    self.dir.join(format!("{:016x}.img", h.finish()))
  }
}

/// Largest allowed width or height for each frame of an animated image. Every
/// frame stays resident (plus one encoded protocol per frame once shown), so
/// frames are held smaller than stills.
pub const MAX_ANIMATED_DIMENSION: u32 = 640;

/// Animations with more frames than this are shown as a still first frame.
pub const MAX_ANIMATION_FRAMES: usize = 300;

/// Animations whose decoded RGBA frames exceed this many bytes in total are
/// shown as a still first frame.
pub const MAX_ANIMATION_BYTES: usize = 64 * 1024 * 1024;

/// Frame delays at or below this are treated as [`DEFAULT_FRAME_DELAY`],
/// matching browsers (many GIFs declare 0 ms and rely on that clamp).
const MIN_FRAME_DELAY: Duration = Duration::from_millis(10);
const DEFAULT_FRAME_DELAY: Duration = Duration::from_millis(100);

/// Longest side, in pixels, that SVGs are rasterized to. Small SVGs are
/// upscaled at most [`SVG_MAX_UPSCALE`] times so icons don't balloon.
const SVG_TARGET_DIMENSION: f32 = 1024.0;
const SVG_MAX_UPSCALE: f32 = 4.0;

/// One frame of an animated image.
#[derive(Debug, Clone)]
pub struct AnimFrame {
  pub image: DynamicImage,
  pub delay: Duration,
}

/// A decoded, display-ready image.
#[derive(Debug, Clone)]
pub enum DecodedImage {
  Still(DynamicImage),
  /// At least two frames, each with a non-zero delay.
  Animated(Vec<AnimFrame>),
  /// A rasterized SVG plus its (preprocessed) source, so it can be drawn
  /// again at a larger size when zoomed in the image viewer.
  Vector {
    raster: DynamicImage,
    source: Arc<str>,
  },
}

impl DecodedImage {
  pub fn frame_count(&self) -> usize {
    match self {
      DecodedImage::Still(_) | DecodedImage::Vector { .. } => 1,
      DecodedImage::Animated(frames) => frames.len(),
    }
  }

  /// The image for frame `index` (clamped to the last frame).
  pub fn frame(&self, index: usize) -> &DynamicImage {
    match self {
      DecodedImage::Still(img) | DecodedImage::Vector { raster: img, .. } => img,
      DecodedImage::Animated(frames) => &frames[index.min(frames.len() - 1)].image,
    }
  }

  /// The frame to show `elapsed` into a looping playback, and how long until
  /// the next frame is due. Stills always return frame 0 and no deadline.
  pub fn frame_at(&self, elapsed: Duration) -> (usize, Option<Duration>) {
    let DecodedImage::Animated(frames) = self else {
      return (0, None);
    };
    let total: u128 = frames.iter().map(|f| f.delay.as_nanos()).sum();
    if total == 0 {
      return (0, None);
    }
    let t = elapsed.as_nanos() % total;
    let mut end = 0u128;
    for (i, f) in frames.iter().enumerate() {
      end += f.delay.as_nanos();
      if t < end {
        let left = u64::try_from(end - t).unwrap_or(u64::MAX);
        return (i, Some(Duration::from_nanos(left)));
      }
    }
    (0, None)
  }
}

/// Decode raw image bytes into a display-ready image.
///
/// * GIFs with more than one frame become [`DecodedImage::Animated`] (frames
///   downscaled to [`MAX_ANIMATED_DIMENSION`]); oversized animations fall
///   back to their first frame.
/// * Other raster formats are downscaled to [`MAX_IMAGE_DIMENSION`].
/// * Anything the `image` crate can't identify is tried as SVG (or SVGZ) and
///   rasterized onto a white background.
pub fn decode_image(bytes: &[u8]) -> Result<DecodedImage, String> {
  match image::guess_format(bytes) {
    Ok(image::ImageFormat::Gif) => decode_gif(bytes),
    Ok(format) => {
      let img = image::load_from_memory_with_format(bytes, format).map_err(|e| e.to_string())?;
      Ok(DecodedImage::Still(limit_size(img, MAX_IMAGE_DIMENSION)))
    }
    Err(image_err) => {
      if looks_like_svg(bytes) {
        decode_svg(bytes)
      } else {
        Err(image_err.to_string())
      }
    }
  }
}

fn limit_size(img: DynamicImage, max: u32) -> DynamicImage {
  if img.width().max(img.height()) > max {
    img.thumbnail(max, max)
  } else {
    img
  }
}

fn decode_gif(bytes: &[u8]) -> Result<DecodedImage, String> {
  use image::AnimationDecoder;

  let decoder =
    image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
  let mut frames: Vec<AnimFrame> = Vec::new();
  let mut total_bytes = 0usize;
  let mut over_budget = false;

  for frame in decoder.into_frames() {
    let frame = match frame {
      Ok(f) => f,
      // A truncated GIF still plays whatever decoded cleanly.
      Err(e) if frames.is_empty() => return Err(e.to_string()),
      Err(_) => break,
    };
    let delay = Duration::from(frame.delay());
    let delay = if delay <= MIN_FRAME_DELAY {
      DEFAULT_FRAME_DELAY
    } else {
      delay
    };
    let image = limit_size(
      DynamicImage::ImageRgba8(frame.into_buffer()),
      MAX_ANIMATED_DIMENSION,
    );
    total_bytes += image.width() as usize * image.height() as usize * 4;
    frames.push(AnimFrame { image, delay });
    if frames.len() > MAX_ANIMATION_FRAMES || total_bytes > MAX_ANIMATION_BYTES {
      over_budget = true;
      break;
    }
  }

  if frames.len() >= 2 && !over_budget {
    return Ok(DecodedImage::Animated(frames));
  }
  frames
    .into_iter()
    .next()
    .map(|f| DecodedImage::Still(f.image))
    .ok_or_else(|| "GIF has no frames".to_string())
}

/// Cheap sniff for SVG text (an `<svg` tag near the start) or gzip (SVGZ).
fn looks_like_svg(bytes: &[u8]) -> bool {
  if bytes.starts_with(&[0x1f, 0x8b]) {
    return true;
  }
  let head = &bytes[..bytes.len().min(4096)];
  String::from_utf8_lossy(head).contains("<svg")
}

/// System font database shared by every SVG rasterization. Loading scans the
/// system font directories (via fontconfig), so it happens once, lazily, the
/// first time an SVG contains text.
static SVG_FONTS: LazyLock<usvg::FontdbResolver> =
  LazyLock::new(|| usvg::FontdbResolver::new(load_svg_fonts));

fn load_svg_fonts() -> usvg::fontdb::Database {
  use usvg::fontdb::{Database, Family, Query};

  let mut db = Database::new();
  db.load_system_fonts();

  // fontdb's generic families default to Windows/macOS names (Times New
  // Roman, Arial, Courier New) that most Linux systems lack. Without a
  // match, text in SVGs that only name web fonts and generics disappears.
  let installed = |db: &Database, name: &str| {
    db.query(&Query {
      families: &[Family::Name(name)],
      ..Query::default()
    })
    .is_some()
  };
  let resolves = |db: &Database, family: Family| {
    db.query(&Query {
      families: &[family],
      ..Query::default()
    })
    .is_some()
  };
  let any_family = db
    .faces()
    .next()
    .and_then(|f| f.families.first())
    .map(|(name, _)| name.clone());
  let pick = |db: &Database, candidates: &[&str]| {
    candidates
      .iter()
      .find(|c| installed(db, c))
      .map(|c| c.to_string())
      .or_else(|| any_family.clone())
  };

  if !resolves(&db, Family::Serif) {
    if let Some(name) = pick(
      &db,
      &[
        "DejaVu Serif",
        "Liberation Serif",
        "Noto Serif",
        "DejaVu Sans",
      ],
    ) {
      db.set_serif_family(name);
    }
  }
  if !resolves(&db, Family::SansSerif) {
    if let Some(name) = pick(
      &db,
      &["DejaVu Sans", "Liberation Sans", "Noto Sans", "Cantarell"],
    ) {
      db.set_sans_serif_family(name);
    }
  }
  if !resolves(&db, Family::Monospace) {
    if let Some(name) = pick(
      &db,
      &[
        "DejaVu Sans Mono",
        "Liberation Mono",
        "Noto Sans Mono",
        "JetBrains Mono",
      ],
    ) {
      db.set_monospace_family(name);
    }
  }
  db
}

/// Rasterize SVG (or gzip-compressed SVGZ) bytes onto a white background.
fn decode_svg(bytes: &[u8]) -> Result<DecodedImage, String> {
  let data = if bytes.starts_with(&[0x1f, 0x8b]) {
    std::borrow::Cow::Owned(usvg::decompress_svgz(bytes).map_err(|e| e.to_string())?)
  } else {
    std::borrow::Cow::Borrowed(bytes)
  };
  let text = std::str::from_utf8(&data).map_err(|e| format!("SVG is not UTF-8: {}", e))?;
  let source: Arc<str> = Arc::from(preprocess_svg(text));
  let tree = parse_svg(&source)?;
  let size = tree.size();
  let longest = size.width().max(size.height());
  let scale = (SVG_TARGET_DIMENSION / longest).min(SVG_MAX_UPSCALE);
  let raster = render_svg_tree(&tree, size.width() * scale, size.height() * scale)?;
  Ok(DecodedImage::Vector { raster, source })
}

/// Rasterize preprocessed SVG `source` (from [`DecodedImage::Vector`]) as
/// large as fits in `max_w` x `max_h` pixels, keeping its aspect ratio.
pub fn rasterize_svg(source: &str, max_w: u32, max_h: u32) -> Result<DynamicImage, String> {
  let tree = parse_svg(source)?;
  let size = tree.size();
  let scale = (max_w.max(1) as f32 / size.width()).min(max_h.max(1) as f32 / size.height());
  render_svg_tree(&tree, size.width() * scale, size.height() * scale)
}

fn parse_svg(text: &str) -> Result<usvg::Tree, String> {
  let options = usvg::Options::default();
  let resolvers = usvg::Resolvers {
    // Embedded data: images are fine; never let a remote SVG read local
    // files through `<image href="/some/path">`.
    image_href: usvg::ImageHrefResolver {
      resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
      resolve_string: Box::new(|_: &str, _: &usvg::Options, _: &usvg::Resolvers| None),
    },
    font: &*SVG_FONTS,
  };
  usvg::Tree::from_str(text, &options, &resolvers).map_err(|e| e.to_string())
}

/// Draw `tree` at `width` x `height` pixels (each clamped to
/// 1..=[`MAX_IMAGE_DIMENSION`]) onto a white background.
fn render_svg_tree(tree: &usvg::Tree, width: f32, height: f32) -> Result<DynamicImage, String> {
  let size = tree.size();
  let max = MAX_IMAGE_DIMENSION as f32;
  let width = width.round().clamp(1.0, max) as u32;
  let height = height.round().clamp(1.0, max) as u32;

  let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
    .ok_or_else(|| format!("invalid SVG raster size {}x{}", width, height))?;
  // Opaque white first: transparent black-on-nothing diagrams would vanish on
  // a dark terminal, and an all-opaque pixmap needs no un-premultiplying.
  pixmap.fill(resvg::tiny_skia::Color::WHITE);
  let transform = resvg::tiny_skia::Transform::from_scale(
    width as f32 / size.width(),
    height as f32 / size.height(),
  );
  resvg::render(tree, transform, &mut pixmap.as_mut());

  image::RgbaImage::from_raw(width, height, pixmap.take())
    .map(DynamicImage::ImageRgba8)
    .ok_or_else(|| "SVG raster buffer size mismatch".to_string())
}

/// Adapt CSS that usvg doesn't understand before parsing:
///
/// * CSS custom properties (`var(--name, fallback)`) are resolved, so paints
///   and fonts written with them survive. `var(--x, fb)` becomes `fb`;
///   `var(--x)` becomes the first `--x: value` declaration in the document
///   (the default, usually light, theme comes first), or nothing if there is
///   none. Double quotes in substituted values become single quotes: the
///   result often lands inside a double-quoted attribute such as
///   `style="font-family:var(--mono)"`.
/// * `@media (prefers-reduced-motion: reduce)` blocks are applied
///   unconditionally (usvg ignores `@media`). A still raster is reduced
///   motion, and SVGs use these rules to hide elements that only make sense
///   while animating (e.g. markers that would otherwise sit at the origin).
fn preprocess_svg(text: &str) -> std::borrow::Cow<'_, str> {
  let text = apply_reduced_motion(text);
  if !text.contains("var(") {
    return text;
  }
  let decls = custom_property_declarations(&text);
  std::borrow::Cow::Owned(substitute_vars(&text, &decls, 0))
}

/// Replace each `@media (prefers-reduced-motion: reduce) { rules }` with
/// `rules`.
fn apply_reduced_motion(text: &str) -> std::borrow::Cow<'_, str> {
  const NEEDLE: &str = "prefers-reduced-motion";
  if !text.contains(NEEDLE) {
    return std::borrow::Cow::Borrowed(text);
  }
  let mut out = String::with_capacity(text.len());
  let mut rest = text;
  while let Some(at) = rest.find("@media") {
    let after = &rest[at + "@media".len()..];
    let Some(open) = after.find('{') else { break };
    let query: String = after[..open]
      .chars()
      .filter(|c| !c.is_whitespace())
      .collect();
    let Some(close) = matching_brace(&after[open + 1..]) else {
      break;
    };
    out.push_str(&rest[..at]);
    if query == "(prefers-reduced-motion:reduce)" {
      out.push_str(&after[open + 1..open + 1 + close]);
    } else {
      out.push_str(&rest[at..at + "@media".len() + open + 1 + close + 1]);
    }
    rest = &after[open + 1 + close + 1..];
  }
  out.push_str(rest);
  std::borrow::Cow::Owned(out)
}

/// Byte offset of the `}` closing an already-opened brace.
fn matching_brace(s: &str) -> Option<usize> {
  let mut depth = 0usize;
  for (i, c) in s.char_indices() {
    match c {
      '{' => depth += 1,
      '}' if depth == 0 => return Some(i),
      '}' => depth -= 1,
      _ => {}
    }
  }
  None
}

/// First declaration of each `--name: value` in the document.
fn custom_property_declarations(text: &str) -> HashMap<&str, &str> {
  let mut decls = HashMap::new();
  let bytes = text.as_bytes();
  let mut i = 0;
  while let Some(off) = text[i..].find("--") {
    let start = i + off;
    i = start + 2;
    // Must start a declaration, not sit inside an identifier or a `var(`.
    let prev = start.checked_sub(1).map(|p| bytes[p]);
    if !matches!(
      prev,
      None | Some(b'{' | b';' | b' ' | b'\n' | b'\t' | b'\r' | b'"')
    ) {
      continue;
    }
    let name_end = start
      + 2
      + text[start + 2..]
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(text.len() - start - 2);
    let rest = text[name_end..].trim_start();
    let Some(value_part) = rest.strip_prefix(':') else {
      continue;
    };
    let value = take_css_value(value_part);
    decls.entry(&text[start..name_end]).or_insert(value.trim());
  }
  decls
}

/// Text up to the end of a CSS declaration value: `;`, `}`, `]` (CDATA end),
/// `<`/`>`, or a `"` that closes the surrounding XML attribute, all outside
/// parentheses. A `"` that opens a CSS string (`"JetBrains Mono"`) is skipped
/// over instead; it's told apart from an attribute end by the next `"`
/// following without any markup (`=`, `<`, `>`) in between.
fn take_css_value(s: &str) -> &str {
  let mut depth = 0usize;
  let mut skip_until = 0usize;
  for (i, c) in s.char_indices() {
    if i < skip_until {
      continue;
    }
    match c {
      '(' => depth += 1,
      ')' if depth > 0 => depth -= 1,
      '"' => match s[i + 1..].find('"') {
        Some(len) if !s[i + 1..i + 1 + len].contains(['=', '<', '>']) => {
          skip_until = i + 1 + len + 1;
        }
        _ => return &s[..i],
      },
      ';' | '}' | ']' | '<' | '>' if depth == 0 => return &s[..i],
      _ => {}
    }
  }
  s
}

fn substitute_vars(text: &str, decls: &HashMap<&str, &str>, depth: u8) -> String {
  let mut out = String::with_capacity(text.len());
  let mut rest = text;
  while let Some(pos) = rest.find("var(") {
    let is_word = rest[..pos]
      .chars()
      .next_back()
      .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    out.push_str(&rest[..pos]);
    if is_word {
      out.push_str("var(");
      rest = &rest[pos + 4..];
      continue;
    }
    let inner_start = pos + 4;
    let Some(close) = matching_paren(&rest[inner_start..]) else {
      // Unbalanced: leave the remainder untouched.
      out.push_str(&rest[pos..]);
      return out;
    };
    let inner = &rest[inner_start..inner_start + close];
    let (name, fallback) = match inner.split_once(',') {
      Some((n, f)) => (n.trim(), Some(f.trim())),
      None => (inner.trim(), None),
    };
    let value = fallback.or_else(|| decls.get(name).copied()).unwrap_or("");
    let value = if depth < 8 && value.contains("var(") {
      substitute_vars(value, decls, depth + 1)
    } else {
      value.to_string()
    };
    out.push_str(&value.replace('"', "'"));
    rest = &rest[inner_start + close + 1..];
  }
  out.push_str(rest);
  out
}

/// Byte offset of the `)` closing an already-opened parenthesis.
fn matching_paren(s: &str) -> Option<usize> {
  let mut depth = 0usize;
  for (i, c) in s.char_indices() {
    match c {
      '(' => depth += 1,
      ')' if depth == 0 => return Some(i),
      ')' => depth -= 1,
      _ => {}
    }
  }
  None
}

/// Decode the payload of a `data:` URL (base64 or percent-encoded).
pub fn decode_data_url(url: &str) -> Result<Vec<u8>, String> {
  use base64::Engine;

  let rest = url
    .strip_prefix("data:")
    .ok_or_else(|| "not a data: URL".to_string())?;
  let (header, payload) = rest
    .split_once(',')
    .ok_or_else(|| "malformed data: URL".to_string())?;
  if header.ends_with(";base64") {
    let cleaned: String = percent_encoding::percent_decode_str(payload)
      .decode_utf8_lossy()
      .chars()
      .filter(|c| !c.is_whitespace())
      .collect();
    let engine = base64::engine::GeneralPurpose::new(
      &base64::alphabet::STANDARD,
      base64::engine::GeneralPurposeConfig::new()
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    );
    engine.decode(cleaned).map_err(|e| e.to_string())
  } else {
    Ok(percent_encoding::percent_decode_str(payload).collect())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
      .write_image(
        &vec![0u8; (width * height * 4) as usize],
        width,
        height,
        image::ExtendedColorType::Rgba8,
      )
      .unwrap();
    out
  }

  fn still(img: DecodedImage) -> DynamicImage {
    match img {
      DecodedImage::Still(img) | DecodedImage::Vector { raster: img, .. } => img,
      DecodedImage::Animated(_) => panic!("expected a still image"),
    }
  }

  /// GIF with one solid-coloured frame per `(rgba, delay_ms)` entry.
  fn gif_bytes(frames: &[([u8; 4], u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    {
      let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
      for &(rgba, ms) in frames {
        let buf = image::RgbaImage::from_pixel(4, 4, image::Rgba(rgba));
        let delay = image::Delay::from_saturating_duration(Duration::from_millis(ms as u64));
        enc
          .encode_frame(image::Frame::from_parts(buf, 0, 0, delay))
          .unwrap();
      }
    }
    out
  }

  fn pixel(img: &DynamicImage, x: u32, y: u32) -> [u8; 4] {
    img.to_rgba8().get_pixel(x, y).0
  }

  #[test]
  fn decode_image_downscales_oversized_images() {
    let img = still(decode_image(&png_bytes(8000, 3000)).unwrap());
    assert!(img.width() <= MAX_IMAGE_DIMENSION);
    assert!(img.height() < 3000);
  }

  #[test]
  fn decode_image_keeps_small_images_unchanged() {
    let img = still(decode_image(&png_bytes(640, 480)).unwrap());
    assert_eq!(img.width(), 640);
    assert_eq!(img.height(), 480);
  }

  #[test]
  fn multi_frame_gif_is_animated_with_clamped_delays() {
    let bytes = gif_bytes(&[([255, 0, 0, 255], 0), ([0, 0, 255, 255], 50)]);
    let DecodedImage::Animated(frames) = decode_image(&bytes).unwrap() else {
      panic!("expected animation");
    };
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].delay, DEFAULT_FRAME_DELAY);
    assert_eq!(frames[1].delay, Duration::from_millis(50));
  }

  #[test]
  fn single_frame_gif_is_still() {
    let img = still(decode_image(&gif_bytes(&[([255, 0, 0, 255], 100)])).unwrap());
    assert_eq!((img.width(), img.height()), (4, 4));
  }

  #[test]
  fn frame_at_loops_and_reports_next_deadline() {
    let frame = |ms| AnimFrame {
      image: DynamicImage::new_rgba8(1, 1),
      delay: Duration::from_millis(ms),
    };
    let anim = DecodedImage::Animated(vec![frame(100), frame(50)]);
    let ms = Duration::from_millis;
    assert_eq!(anim.frame_at(ms(0)), (0, Some(ms(100))));
    assert_eq!(anim.frame_at(ms(120)), (1, Some(ms(30))));
    assert_eq!(anim.frame_at(ms(150)), (0, Some(ms(100))));
    assert_eq!(anim.frame_at(ms(1040)), (1, Some(ms(10))));
    let s = DecodedImage::Still(DynamicImage::new_rgba8(1, 1));
    assert_eq!(s.frame_at(ms(500)), (0, None));
  }

  #[test]
  fn svg_rasterizes_on_white() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50">
      <rect x="0" y="0" width="50" height="50" fill="#ff0000"/></svg>"##;
    let img = still(decode_image(svg).unwrap());
    // 100x50 would need 10x to reach the 1024 target; the 4x upscale cap wins.
    assert_eq!((img.width(), img.height()), (400, 200));
    assert_eq!(pixel(&img, 10, 10), [255, 0, 0, 255]);
    assert_eq!(pixel(&img, 390, 190), [255, 255, 255, 255]);
  }

  #[test]
  fn svg_keeps_source_and_rasterizes_into_box() {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"/>"#;
    let DecodedImage::Vector { source, .. } = decode_image(svg).unwrap() else {
      panic!("expected vector image");
    };
    let img = rasterize_svg(&source, 3000, 600).unwrap();
    assert_eq!((img.width(), img.height()), (1200, 600));
    let img = rasterize_svg(&source, 500, 2000).unwrap();
    assert_eq!((img.width(), img.height()), (500, 250));
    // Capped at MAX_IMAGE_DIMENSION.
    let img = rasterize_svg(&source, 100_000, 100_000).unwrap();
    assert_eq!(img.width(), MAX_IMAGE_DIMENSION);
    let anim = DecodedImage::Vector {
      raster: DynamicImage::new_rgba8(1, 1),
      source,
    };
    assert_eq!(anim.frame_count(), 1);
    assert_eq!(anim.frame_at(Duration::from_secs(3)), (0, None));
  }

  #[test]
  fn large_svg_is_scaled_to_target() {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="2048" height="512"/>"#;
    let img = still(decode_image(svg).unwrap());
    assert_eq!((img.width(), img.height()), (1024, 256));
  }

  #[test]
  fn svg_css_variables_resolve() {
    // Mirrors real-world SVGs: a double-quoted root style using a variable
    // whose value contains quotes, and paints with var() fallbacks.
    let svg = br#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" style="display:block;font-family:var(--mono)"><style><![CDATA[:root{--paper:#f5f2ec;--mono:"JetBrains Mono", ui-monospace, monospace;--accent:#9e3413;}
@media (prefers-color-scheme: dark){:root{--paper:#15171a;}}]]></style>
  <rect x="0" y="0" width="100" height="50" fill="var(--paper, #f5f2ec)"/>
  <rect x="0" y="50" width="100" height="50" fill="var(--accent)"/>
  <path d="M0 25H100" stroke="var(--accent, #9e3413)" stroke-width="10"/>
</svg>"#;
    let img = still(decode_image(svg).unwrap());
    let (w, h) = (img.width(), img.height());
    assert_eq!(pixel(&img, w / 2, h / 8), [0xf5, 0xf2, 0xec, 255]);
    assert_eq!(pixel(&img, w / 2, h / 4), [0x9e, 0x34, 0x13, 255]);
    assert_eq!(pixel(&img, w / 2, h * 3 / 4), [0x9e, 0x34, 0x13, 255]);
  }

  #[test]
  fn preprocess_svg_applies_reduced_motion_only() {
    let src = "<style>@media (prefers-reduced-motion: reduce) { .m { display: none } }\n@media (prefers-color-scheme: dark){:root{--a:#000;}}</style>";
    let out = preprocess_svg(src);
    assert!(out.contains("<style> .m { display: none } \n@media (prefers-color-scheme: dark){:root{--a:#000;}}</style>"), "{}", out);
  }

  #[test]
  fn preprocess_svg_substitutes_vars() {
    let src = r#"<style>:root{--c: rgb(1, 2, 3);--f:"A B", serif}</style><g fill="var(--x, rgb(4, 5, 6))" stroke="var(--c)" style="font-family:var(--f)" opacity="var(--missing)"/>"#;
    let out = preprocess_svg(src);
    assert!(out.contains(r#"fill="rgb(4, 5, 6)""#), "{}", out);
    assert!(out.contains(r#"stroke="rgb(1, 2, 3)""#), "{}", out);
    assert!(
      out.contains(r#"style="font-family:'A B', serif""#),
      "{}",
      out
    );
    assert!(out.contains(r#"opacity="""#), "{}", out);
    assert!(matches!(
      preprocess_svg("<svg/>"),
      std::borrow::Cow::Borrowed(_)
    ));
  }

  #[test]
  fn data_url_decoding() {
    assert_eq!(
      decode_data_url("data:image/svg+xml;base64,PHN2Zy8+").unwrap(),
      b"<svg/>"
    );
    // Padding is optional: "<svg>" is "PHN2Zz4=" padded.
    assert_eq!(
      decode_data_url("data:image/svg+xml;base64,PHN2Zz4").unwrap(),
      b"<svg>"
    );
    assert_eq!(
      decode_data_url("data:image/svg+xml,%3Csvg%2F%3E").unwrap(),
      b"<svg/>"
    );
    assert_eq!(
      decode_data_url("data:image/svg+xml;utf8,<svg/>").unwrap(),
      b"<svg/>"
    );
    assert!(decode_data_url("https://example.com/a.png").is_err());
  }

  #[test]
  fn decode_image_rejects_garbage() {
    assert!(decode_image(b"not an image").is_err());
  }

  #[test]
  fn disk_cache_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let cache = DiskImageCache::new(dir.path().to_path_buf());
    let url = "https://example.com/photo.png";
    assert!(cache.get(url).is_none());
    cache.put(url, b"bytes");
    assert_eq!(cache.get(url).unwrap(), b"bytes");
  }

  #[test]
  fn disk_cache_keys_by_url() {
    let dir = tempfile::tempdir().unwrap();
    let cache = DiskImageCache::new(dir.path().to_path_buf());
    cache.put("https://example.com/a.png", b"a");
    cache.put("https://example.com/b.png", b"b");
    assert_eq!(cache.get("https://example.com/a.png").unwrap(), b"a");
    assert_eq!(cache.get("https://example.com/b.png").unwrap(), b"b");
  }
}
