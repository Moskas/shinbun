use crate::feeds::{EntryKey, Feed, FeedEntry};
use crate::image_cache::DecodedImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppState {
  BrowsingFeeds,
  BrowsingEntries,
  ViewingEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListPane {
  Feeds,
  Tags,
}

/// Represents a feed or query feed in the display list.
///
/// `Regular` stores an *index* into `App::feeds` rather than a clone of the
/// feed data.  This means feed content lives in exactly one place in memory
/// (`App::feeds`) and the display list is just a thin index + query layer.
#[derive(Debug, Clone)]
pub enum DisplayFeed {
  /// Index into App::feeds — zero extra allocation.
  Regular(usize),
  /// A query feed with aggregated entries (cross-feed, so must own its data).
  Query {
    name: String,
    entries: Vec<FeedEntry>,
  },
}

impl DisplayFeed {
  /// Resolve the display title, borrowing from `feeds` for Regular variants.
  pub fn title<'a>(&'a self, feeds: &'a [Feed]) -> &'a str {
    match self {
      DisplayFeed::Regular(i) => feeds.get(*i).map(|f| f.title.as_str()).unwrap_or(""),
      DisplayFeed::Query { name, .. } => name,
    }
  }

  /// Resolve the entry slice, borrowing from `feeds` for Regular variants.
  pub fn entries<'a>(&'a self, feeds: &'a [Feed]) -> &'a [FeedEntry] {
    match self {
      DisplayFeed::Regular(i) => feeds.get(*i).map(|f| f.entries.as_slice()).unwrap_or(&[]),
      DisplayFeed::Query { entries, .. } => entries,
    }
  }

  pub fn is_query(&self) -> bool {
    matches!(self, DisplayFeed::Query { .. })
  }

  /// Identity of the entry at `entry_idx`. Query entries carry their source
  /// feed URL; for Regular variants it comes from the feed itself.
  pub fn entry_key(&self, feeds: &[Feed], entry_idx: usize) -> Option<EntryKey> {
    let entry = self.entries(feeds).get(entry_idx)?;
    let feed_url = match self {
      DisplayFeed::Regular(i) => &feeds.get(*i)?.url,
      DisplayFeed::Query { .. } => entry.feed_url.as_ref()?,
    };
    Some(EntryKey::new(feed_url, entry))
  }
}

/// Entries awaiting the user's confirmation before being deleted.
///
/// Holds identities rather than list positions: a background feed update while
/// the popup is open can shift positions.
#[derive(Debug)]
pub struct PendingDelete {
  pub keys: Vec<EntryKey>,
  pub message: String,
}

/// What the user is looking at, captured before the feed data is replaced so
/// the same feed and entries can be found again afterwards.
#[derive(Debug)]
pub struct ViewAnchor {
  /// URL of the selected feed; `None` for query feeds, whose position is fixed.
  pub feed_url: Option<String>,
  pub selected: Option<EntryKey>,
  pub open: Option<EntryKey>,
}

/// Messages sent from background tasks to update feeds
#[derive(Clone)]
pub enum FeedUpdate {
  /// Replace all feeds with new data
  Replace(Vec<Feed>),
  UpdateSingle(Feed),
  /// Report progress on a specific feed
  FetchingFeed(String),
  /// Report a feed that failed to fetch or parse
  FeedError {
    name: String,
    error: String,
  },
  /// A feed was intentionally skipped because its refresh interval has not elapsed
  SkippedFeed(String),
  /// All feeds finished fetching — reload from cache now
  FetchComplete,
  /// A background image fetch completed successfully
  ImageReady {
    url: String,
    image: DecodedImage,
  },
  /// A sharp SVG re-rasterization for the image viewer finished
  ViewerRaster {
    request: super::image_viewer::SharpRequest,
    image: image::DynamicImage,
  },
  /// A background image fetch failed
  ImageError {
    url: String,
    error: String,
  },
}

#[derive(Debug, Clone)]
pub struct FeedError {
  pub name: String,
  pub error: String,
}
