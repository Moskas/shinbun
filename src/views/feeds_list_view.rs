use crate::app::{
  AddFeedField, AddFeedForm, AppState, DisplayFeed, FeedError, InputState, ListPane, LoadingState,
  SaveEntryForm, TextInput,
};
use crate::feeds::{EntryKey, Feed, FeedEntry};
use crate::theme::Theme;
use ratatui::{
  prelude::*,
  symbols::border,
  widgets::{
    Block, Borders, Cell, Clear, Padding, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, StatefulWidget, Table, TableState, Wrap,
  },
};
use std::collections::HashSet;

// ─── String helpers ───────────────────────────────────────────────────────────

/// Truncate `s` to at most `max_chars` terminal columns.  If truncation is
/// needed the last character is replaced with `…` so the column width is always
/// ≤ `max_chars`.
fn truncate_feed_title(s: &str, max_chars: usize) -> String {
  let char_count = s.chars().count();
  if char_count <= max_chars {
    s.to_string()
  } else if max_chars <= 1 {
    "…".to_string()
  } else {
    let truncated: String = s.chars().take(max_chars - 1).collect();
    format!("{}…", truncated)
  }
}

// ─── Date formatting ──────────────────────────────────────────────────────────

fn format_entry_date(date_str: Option<&str>) -> String {
  let date_str = match date_str {
    Some(s) if !s.is_empty() => s,
    _ => return "     ".to_string(),
  };

  if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(date_str) {
    return dt.format("%d %b").to_string();
  }
  if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(date_str) {
    return dt.format("%d %b").to_string();
  }

  use chrono::NaiveDate;
  if let Ok(d) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
    return d.format("%d %b").to_string();
  }
  if let Ok(d) = NaiveDate::parse_from_str(date_str, "%d/%m/%Y") {
    return d.format("%d %b").to_string();
  }
  if let Ok(d) = NaiveDate::parse_from_str(date_str, "%m/%d/%Y") {
    return d.format("%d %b").to_string();
  }

  "     ".to_string()
}

// ─── Row builders ─────────────────────────────────────────────────────────────

/// Build a Table Row for a feed, returning the row and the display width of the
/// count column so callers can compute the column width without re-iterating.
/// `raw_feeds` is the canonical feed list used to resolve Regular indices.
fn feed_row(feed: &DisplayFeed, raw_feeds: &[Feed], theme: &Theme) -> (Row<'static>, u16) {
  let entries = feed.entries(raw_feeds);
  let total = entries.len();
  let unread = entries.iter().filter(|e| !e.read).count();

  let count_str = format!("{}/{}", unread, total);
  let title = feed.title(raw_feeds).to_string();
  let width = count_str.len() as u16;

  let style = if unread == 0 {
    theme.read_style()
  } else {
    Style::default()
  };

  let row = Row::new(vec![
    Cell::from(
      Text::from(count_str)
        .alignment(Alignment::Right)
        .fg(theme.count),
    ),
    Cell::from(title),
  ])
  .style(style);

  (row, width)
}

/// Entry title with its favourite and mark indicators in front.
fn entry_title(entry: &FeedEntry, marked: bool, theme: &Theme) -> Line<'static> {
  let mut spans = Vec::new();
  if marked {
    spans.push(Span::styled("● ", Style::default().fg(theme.highlight_fg)));
  }
  if entry.starred {
    spans.push(Span::styled("★ ", Style::default().fg(theme.starred)));
  }
  spans.push(Span::raw(entry.title.clone()));
  Line::from(spans)
}

/// Build a Table Row for an entry.
/// `source_col_width` is the effective (already-capped) column width for the
/// feed-source column; it is only used when `is_query` is true.
fn entry_row(
  entry: &FeedEntry,
  marked: bool,
  is_query: bool,
  source_col_width: u16,
  theme: &Theme,
) -> Row<'static> {
  let date = format_entry_date(entry.published.as_deref());

  let date_style = if entry.read {
    theme.read_style()
  } else {
    Style::default().fg(theme.date)
  };

  let source_style = if entry.read {
    theme.read_style()
  } else {
    Style::default().fg(theme.source)
  };

  let title_style = if entry.read {
    theme.read_style()
  } else {
    Style::default().bold()
  };

  if is_query {
    let raw = entry.feed_title.clone().unwrap_or_default();
    let source = truncate_feed_title(&raw, source_col_width as usize);
    Row::new(vec![
      Cell::from(date.clone()).style(date_style),
      Cell::from(Text::from(source).alignment(Alignment::Left)).style(source_style),
      Cell::from(entry_title(entry, marked, theme)).style(title_style),
    ])
  } else {
    Row::new(vec![
      Cell::from(date.clone()).style(date_style),
      Cell::from(entry_title(entry, marked, theme)).style(title_style),
    ])
  }
}

/// Build a Table Row for an entry with a custom foreground color for search highlighting.
/// `source_col_width` is the effective (already-capped) column width for the
/// feed-source column; it is only used when `is_query` is true.
fn entry_row_with_style(
  entry: &FeedEntry,
  marked: bool,
  is_query: bool,
  fg_color: Option<Color>,
  source_col_width: u16,
  theme: &Theme,
) -> Row<'static> {
  let date = format_entry_date(entry.published.as_deref());

  let date_style = if entry.read {
    Style::default().fg(fg_color.unwrap_or(theme.read))
  } else if fg_color.is_some() {
    Style::default().fg(fg_color.unwrap())
  } else {
    Style::default().fg(theme.date)
  };

  let source_style = if entry.read {
    Style::default().fg(fg_color.unwrap_or(theme.read))
  } else if fg_color.is_some() {
    Style::default().fg(fg_color.unwrap())
  } else {
    Style::default().fg(theme.source)
  };

  let title_style = if entry.read {
    Style::default().fg(fg_color.unwrap_or(theme.read))
  } else if fg_color.is_some() {
    Style::default().fg(fg_color.unwrap()).bold()
  } else {
    Style::default().bold()
  };

  if is_query {
    let raw = entry.feed_title.clone().unwrap_or_default();
    let source = truncate_feed_title(&raw, source_col_width as usize);
    Row::new(vec![
      Cell::from(date.clone()).style(date_style),
      Cell::from(Text::from(source).alignment(Alignment::Left)).style(source_style),
      Cell::from(entry_title(entry, marked, theme)).style(title_style),
    ])
  } else {
    Row::new(vec![
      Cell::from(date.clone()).style(date_style),
      Cell::from(entry_title(entry, marked, theme)).style(title_style),
    ])
  }
}

// ─── Public render entry-point ────────────────────────────────────────────────

/// Bundled parameters for the feeds list view (everything except `Frame`).
pub struct FeedsViewState<'a> {
  pub raw_feeds: &'a [Feed],
  pub display_feeds: &'a [DisplayFeed],
  pub feed_state: &'a mut TableState,
  pub entry_state: &'a mut TableState,
  pub app_state: AppState,
  pub list_pane: ListPane,
  pub tag_list: &'a [(String, usize)],
  pub tag_state: &'a mut TableState,
  pub show_borders: bool,
  pub show_scrollbar: bool,
  pub loading_state: &'a LoadingState,
  pub current_feed: Option<&'a str>,
  pub feed_errors: &'a [FeedError],
  pub show_error_popup: bool,
  pub error_scroll: &'a mut usize,
  pub hide_read: bool,
  pub compact_mode: bool,
  pub search_active: bool,
  pub search_query: &'a str,
  /// Char index of the cursor within `search_query`, for positioning the
  /// real terminal cursor over the search bar.
  pub search_cursor: usize,
  pub search_matches: &'a [usize],
  pub search_match_cursor: usize,
  /// Input state of the query prompt, when it is open.
  pub query_prompt: Option<&'a InputState>,
  pub marked_entries: &'a HashSet<EntryKey>,
  pub theme: &'a Theme,
}

pub fn render(frame: &mut Frame, area: Rect, s: &mut FeedsViewState) {
  let theme = s.theme;
  let title = match s.app_state {
    AppState::BrowsingFeeds => match s.list_pane {
      ListPane::Feeds => {
        let total_entries: usize = s
          .display_feeds
          .iter()
          .map(|f| f.entries(s.raw_feeds).len())
          .sum();
        let total_unread: usize = s
          .display_feeds
          .iter()
          .map(|f| f.entries(s.raw_feeds).iter().filter(|e| !e.read).count())
          .sum();
        format!(
          " Shinbun - Your feeds ({} unread, {} total) ",
          total_unread, total_entries
        )
      }
      ListPane::Tags => {
        let tag_count = s.tag_list.len();
        format!(
          " Shinbun - Tags ({}{}) ",
          tag_count,
          if tag_count == 1 { " tag" } else { " tags" }
        )
      }
    },
    AppState::BrowsingEntries => {
      if let Some(feed_idx) = s.feed_state.selected() {
        if let Some(feed) = s.display_feeds.get(feed_idx) {
          let feed_title = feed.title(s.raw_feeds);
          let entries = feed.entries(s.raw_feeds);
          let total = entries.len();
          let unread = entries.iter().filter(|e| !e.read).count();
          let marked = match s.marked_entries.len() {
            0 => String::new(),
            n => format!(", {} marked", n),
          };
          format!(
            " Shinbun - Articles in feed '{}' ({} unread, {} total{}) ",
            feed_title, unread, total, marked
          )
        } else {
          " Shinbun - Your feeds ".to_string()
        }
      } else {
        "Shinbun - Your feeds".to_string()
      }
    }
    AppState::ViewingEntry => "Shinbun".to_string(),
  };

  let title = Span::styled(title, theme.title_style());

  let mut instruction_spans = vec![" Help ".into(), "<?> ".bold()];
  if !s.feed_errors.is_empty() {
    instruction_spans.push(" Errors ".into());
    instruction_spans.push("<e> ".bold());
  }
  let instructions = instruction_spans;

  let outer_block = if s.show_borders {
    Block::default()
      .title(title)
      .title_bottom(instructions)
      .borders(Borders::ALL)
      .border_style(theme.border_style())
      .border_set(border::PLAIN)
  } else {
    Block::default().title(title).title_bottom(instructions)
  };

  let inner_area = outer_block.inner(area);
  outer_block.render(area, frame.buffer_mut());

  // Reserve a line at the bottom for the search bar or query prompt
  let (main_area, search_area) = if s.search_active || s.query_prompt.is_some() {
    let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner_area);
    (chunks[0], Some(chunks[1]))
  } else {
    (inner_area, None)
  };

  match s.list_pane {
    ListPane::Feeds => {
      render_main_pane(
        frame,
        main_area,
        s.raw_feeds,
        s.display_feeds,
        s.feed_state,
        s.entry_state,
        s.app_state,
        s.show_borders,
        s.loading_state,
        s.hide_read,
        s.compact_mode,
        s.search_active,
        s.search_query,
        s.search_matches,
        s.marked_entries,
        theme,
      );
    }
    ListPane::Tags => {
      render_tags_pane(
        frame,
        main_area,
        s.tag_list,
        s.tag_state,
        s.loading_state,
        SearchParams {
          active: s.search_active,
          query: s.search_query,
          matches: s.search_matches,
        },
        theme,
      );
    }
  }

  if let Some(search_rect) = search_area {
    if let Some(input) = s.query_prompt {
      render_query_prompt(frame, search_rect, input, theme);
    } else {
      render_search_bar(
        frame,
        search_rect,
        s.search_query,
        s.search_cursor,
        s.search_matches,
        s.search_match_cursor,
        theme,
      );
    }
  }

  if s.show_error_popup {
    render_error_popup(
      frame,
      area,
      s.feed_errors,
      s.error_scroll,
      s.show_scrollbar,
      theme,
    );
  }
  if s.loading_state.should_show_popup() {
    render_loading_popup(frame, area, s.loading_state, s.current_feed, theme);
  }
}

#[allow(clippy::too_many_arguments)]
fn render_main_pane(
  frame: &mut Frame,
  area: Rect,
  raw_feeds: &[Feed],
  display_feeds: &[DisplayFeed],
  feed_state: &mut TableState,
  entry_state: &mut TableState,
  app_state: AppState,
  show_borders: bool,
  loading_state: &LoadingState,
  hide_read: bool,
  compact_mode: bool,
  search_active: bool,
  search_query: &str,
  search_matches: &[usize],
  marked_entries: &HashSet<EntryKey>,
  theme: &Theme,
) {
  match app_state {
    AppState::BrowsingFeeds => {
      let mut max_count_width = 5u16;
      let feed_rows: Vec<Row> = if display_feeds.is_empty() {
        let msg = if loading_state.is_loading {
          format!(" {} Loading feeds...", loading_state.spinner_frame())
        } else {
          " No feeds configured. Press 'r' to load.".to_string()
        };
        vec![Row::new(vec![Cell::from(""), Cell::from(msg)])]
      } else if search_active && !search_query.is_empty() {
        // When searching, dim non-matching rows
        display_feeds
          .iter()
          .enumerate()
          .map(|(i, f)| {
            let (row, width) = feed_row(f, raw_feeds, theme);
            max_count_width = max_count_width.max(width);
            if search_matches.contains(&i) {
              row
            } else {
              row.style(theme.read_style())
            }
          })
          .collect()
      } else {
        display_feeds
          .iter()
          .map(|f| {
            let (row, width) = feed_row(f, raw_feeds, theme);
            max_count_width = max_count_width.max(width);
            row
          })
          .collect()
      };

      let count_width = max_count_width;

      let feed_widths = [Constraint::Length(count_width), Constraint::Fill(1)];

      let feeds_table = Table::new(feed_rows, feed_widths)
        .block(create_feed_block(show_borders))
        .header(
          Row::new(vec!["Count", "Feeds"])
            .style(theme.header_style())
            .top_margin(0),
        )
        .column_spacing(2)
        .row_highlight_style(theme.row_highlight_bold_style());

      StatefulWidget::render(feeds_table, area, frame.buffer_mut(), feed_state);
    }

    AppState::BrowsingEntries | AppState::ViewingEntry => {
      let selected_feed_idx = feed_state.selected().unwrap_or(0);
      let (entry_rows, is_query, source_width) = build_entry_rows(
        display_feeds,
        raw_feeds,
        selected_feed_idx,
        hide_read,
        compact_mode,
        search_active,
        search_query,
        search_matches,
        area.width,
        marked_entries,
        theme,
      );

      let entry_widths = entry_column_widths(is_query, source_width);

      let entry_header = if is_query && source_width > 0 {
        Row::new(vec!["Date", "Feed", "Title"])
          .style(theme.header_style())
          .top_margin(0)
      } else {
        Row::new(vec!["Date", "Title"])
          .style(theme.header_style())
          .top_margin(0)
      };

      let entries_table = Table::new(entry_rows, entry_widths)
        .block(create_entry_block(show_borders))
        .header(entry_header)
        .column_spacing(2)
        .row_highlight_style(theme.row_highlight_bold_style());

      StatefulWidget::render(entries_table, area, frame.buffer_mut(), entry_state);
    }
  }
}

#[derive(Clone, Copy)]
struct SearchParams<'a> {
  active: bool,
  query: &'a str,
  matches: &'a [usize],
}

fn render_tags_pane(
  frame: &mut Frame,
  area: Rect,
  tag_list: &[(String, usize)],
  tag_state: &mut TableState,
  loading_state: &LoadingState,
  search: SearchParams,
  theme: &Theme,
) {
  let tag_rows: Vec<Row> = if tag_list.is_empty() {
    let msg = if loading_state.is_loading {
      format!(" {} Loading feeds...", loading_state.spinner_frame())
    } else {
      " No tags configured.".to_string()
    };
    vec![Row::new(vec![Cell::from(""), Cell::from(msg)])]
  } else if search.active && !search.query.is_empty() {
    tag_list
      .iter()
      .enumerate()
      .map(|(i, (name, count))| {
        let count_str = count.to_string();
        let row = Row::new(vec![
          Cell::from(
            Text::from(count_str)
              .alignment(Alignment::Right)
              .fg(theme.count),
          ),
          Cell::from(name.clone()),
        ]);
        if search.matches.contains(&i) {
          row
        } else {
          row.style(theme.read_style())
        }
      })
      .collect()
  } else {
    tag_list
      .iter()
      .map(|(name, count)| {
        let count_str = count.to_string();
        Row::new(vec![
          Cell::from(
            Text::from(count_str)
              .alignment(Alignment::Right)
              .fg(theme.count),
          ),
          Cell::from(name.clone()),
        ])
      })
      .collect()
  };

  let count_width = tag_list
    .iter()
    .map(|(_, c)| c.to_string().len() as u16)
    .max()
    .unwrap_or(5)
    .max(5);

  let tag_widths = [Constraint::Length(count_width), Constraint::Fill(1)];

  let tags_table = Table::new(tag_rows, tag_widths)
    .block(create_feed_block(false))
    .header(
      Row::new(vec!["Count", "Tags"])
        .style(theme.header_style())
        .top_margin(0),
    )
    .column_spacing(2)
    .row_highlight_style(theme.row_highlight_style());

  StatefulWidget::render(tags_table, area, frame.buffer_mut(), tag_state);
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

/// Width of the date column in the entries table.
const DATE_COL_WIDTH: u16 = 6;

/// Compute the capped width for the feed-source column.
///
/// The cap ensures the title column keeps at least ⅔ of the space that remains
/// after the fixed date column and column spacings are subtracted.  The
/// horizontal padding (1 cell each side) of the entry block is also accounted
/// for so the arithmetic is anchored to actual terminal columns. The column is
/// also hard-capped at 15 chars so a single long feed name doesn't stretch the
/// column past what's jarring next to short ones.
///
/// * `area_width`   – full width of the area rect passed to the entries table
/// * `raw_max`      – actual maximum feed-title length across visible entries
fn compute_source_cap(area_width: u16, raw_max: u16) -> u16 {
  // Subtract: 2 (block padding) + DATE_COL_WIDTH + 4 (two column_spacing(2) gaps)
  let avail = area_width.saturating_sub(2 + DATE_COL_WIDTH + 4);
  let cap = (avail / 3).clamp(8, 15); // source ≤ ⅓ of remaining, clamped to [8, 15]
  raw_max.min(cap)
}

/// Build entry rows for the selected feed, returning (rows, is_query, effective_source_col_width).
/// When `hide_read` is true, entries marked as read are excluded from the result.
/// When `compact_mode` is true, the feed-source column is dropped for query feeds.
/// `area_width` is used to cap the feed-source column so the title column is never starved.
#[allow(clippy::too_many_arguments)]
fn build_entry_rows(
  display_feeds: &[DisplayFeed],
  raw_feeds: &[Feed],
  selected_feed_idx: usize,
  hide_read: bool,
  compact_mode: bool,
  search_active: bool,
  search_query: &str,
  search_matches: &[usize],
  area_width: u16,
  marked_entries: &HashSet<EntryKey>,
  theme: &Theme,
) -> (Vec<Row<'static>>, bool, u16) {
  if let Some(feed) = display_feeds.get(selected_feed_idx) {
    let all_entries = feed.entries(raw_feeds);

    // Apply the hide-read filter
    let entries: Vec<(usize, &FeedEntry)> = all_entries
      .iter()
      .enumerate()
      .filter(|(_, e)| !hide_read || !e.read)
      .collect();

    if entries.is_empty() {
      return (
        vec![Row::new(vec![
          Cell::from(""),
          Cell::from(if hide_read {
            "No unread entries"
          } else {
            "No entries"
          }),
        ])],
        false,
        0,
      );
    }

    let is_query = feed.is_query() && !compact_mode;

    // Raw maximum width of all feed-title strings in this view.
    let raw_source_width: u16 = if is_query {
      entries
        .iter()
        .map(|(_, e)| {
          e.feed_title
            .as_deref()
            .map(|t| t.chars().count() as u16)
            .unwrap_or(0)
        })
        .max()
        .unwrap_or(0)
    } else {
      0
    };

    // Apply the responsive cap so narrow terminals keep enough room for titles.
    let source_col_width = if is_query {
      compute_source_cap(area_width, raw_source_width)
    } else {
      0
    };

    let rows: Vec<Row> = entries
      .iter()
      .enumerate()
      .map(|(i, &(real_idx, e))| {
        let marked = !marked_entries.is_empty()
          && feed
            .entry_key(raw_feeds, real_idx)
            .is_some_and(|key| marked_entries.contains(&key));
        if search_active && !search_query.is_empty() && search_matches.contains(&i) {
          if e.read {
            entry_row_with_style(
              e,
              marked,
              is_query,
              Some(theme.search_match_read),
              source_col_width,
              theme,
            )
          } else {
            entry_row(e, marked, is_query, source_col_width, theme)
          }
        } else if search_active && !search_query.is_empty() {
          entry_row_with_style(
            e,
            marked,
            is_query,
            Some(theme.search_dim),
            source_col_width,
            theme,
          )
        } else {
          entry_row(e, marked, is_query, source_col_width, theme)
        }
      })
      .collect();

    (rows, is_query, source_col_width)
  } else {
    (vec![], false, 0)
  }
}

/// Column width constraints for the entries table.
fn entry_column_widths(is_query: bool, source_width: u16) -> Vec<Constraint> {
  if is_query && source_width > 0 {
    vec![
      Constraint::Length(DATE_COL_WIDTH),
      Constraint::Length(source_width),
      Constraint::Fill(1),
    ]
  } else {
    vec![Constraint::Length(DATE_COL_WIDTH), Constraint::Fill(1)]
  }
}

// ─── Blocks ───────────────────────────────────────────────────────────────────

fn create_feed_block(_show_borders: bool) -> Block<'static> {
  Block::default().padding(Padding::horizontal(1))
}

fn create_entry_block(_show_borders: bool) -> Block<'static> {
  Block::default().padding(Padding::horizontal(1))
}

// ─── Search bar ───────────────────────────────────────────────────────────────

fn render_search_bar(
  frame: &mut Frame,
  area: Rect,
  query: &str,
  cursor: usize,
  matches: &[usize],
  match_cursor: usize,
  theme: &Theme,
) {
  let match_info = if query.is_empty() {
    String::new()
  } else if matches.is_empty() {
    " [no matches]".to_string()
  } else {
    format!(" [{}/{}]", match_cursor + 1, matches.len())
  };

  let match_style = if !query.is_empty() && matches.is_empty() {
    Style::default().fg(theme.search_no_match)
  } else {
    Style::default().fg(theme.search_info)
  };

  render_input_line(
    frame,
    area,
    " / ",
    query,
    cursor,
    Span::styled(match_info, match_style),
    theme,
  );
}

fn render_query_prompt(frame: &mut Frame, area: Rect, input: &InputState, theme: &Theme) {
  let query = &input.query_input;
  let info = match &input.query_error {
    Some(error) => Span::styled(
      format!(" [{}]", error),
      Style::default().fg(theme.search_no_match),
    ),
    None if query.trim().is_empty() => Span::styled(
      "  +tag -tag +unread +starred @2-weeks-ago word !word",
      Style::default().fg(theme.search_info),
    ),
    None => Span::styled(
      format!(" [{} matching]", input.query_matches),
      Style::default().fg(theme.search_info),
    ),
  };
  render_input_line(frame, area, " Query: ", query, query.cursor, info, theme);
}

/// Draw a one-line text input with a prompt before it and `info` after it.
pub(super) fn render_input_line(
  frame: &mut Frame,
  area: Rect,
  prompt: &'static str,
  value: &str,
  cursor: usize,
  info: Span,
  theme: &Theme,
) {
  let line = Line::from(vec![
    Span::styled(prompt, Style::default().bold().fg(theme.search_prompt)),
    Span::raw(value.to_string()),
    info,
  ]);
  Paragraph::new(line).render(area, frame.buffer_mut());

  // Real terminal cursor, positioned over the text so it moves with
  // Left/Right/Home/End instead of being glued to the end of the string.
  let cursor_col =
    unicode_width::UnicodeWidthStr::width(value.chars().take(cursor).collect::<String>().as_str())
      as u16;
  frame.set_cursor_position((area.x + prompt.len() as u16 + cursor_col, area.y));
}

// ─── Popups ───────────────────────────────────────────────────────────────────

fn render_error_popup(
  frame: &mut Frame,
  area: Rect,
  feed_errors: &[FeedError],
  scroll: &mut usize,
  show_scrollbar: bool,
  theme: &Theme,
) {
  let popup_width = area.width.saturating_sub(10).min(80);
  let popup_height = (feed_errors.len() as u16 + 4).min(area.height.saturating_sub(4));

  let popup_area = Rect {
    x: area.x + (area.width.saturating_sub(popup_width)) / 2,
    y: area.y + (area.height.saturating_sub(popup_height)) / 2,
    width: popup_width,
    height: popup_height,
  };

  Clear.render(popup_area, frame.buffer_mut());

  let error_text: Vec<Line> = feed_errors
    .iter()
    .map(|e| Line::from(format!(" {} : {}", e.name, e.error)))
    .collect();

  let content_len = error_text.len();

  let block = Block::default()
    .title(Span::styled(
      " Feed Errors ",
      Style::default().bold().fg(theme.error_title),
    ))
    .title_bottom(" <e>/<Esc> close, <d> dismiss ".dim())
    .borders(Borders::ALL)
    .border_style(Style::new().fg(theme.error_border))
    .border_set(border::PLAIN);

  let inner_height = block.inner(popup_area).height as usize;
  let max_scroll = content_len.saturating_sub(inner_height);
  *scroll = (*scroll).min(max_scroll);

  let popup = Paragraph::new(error_text)
    .block(block)
    .scroll((*scroll as u16, 0))
    .wrap(Wrap { trim: false });

  popup.render(popup_area, frame.buffer_mut());

  if content_len > inner_height && show_scrollbar {
    let scrollbar_area = Rect {
      x: popup_area.x + popup_area.width.saturating_sub(1),
      y: popup_area.y + 1,
      width: 1,
      height: popup_area.height.saturating_sub(2),
    };

    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
      .begin_symbol(Some("▲"))
      .end_symbol(Some("▼"));

    let mut scrollbar_state = ScrollbarState::new(max_scroll + 1).position(*scroll);
    scrollbar.render(scrollbar_area, frame.buffer_mut(), &mut scrollbar_state);
  }
}

fn render_loading_popup(
  frame: &mut Frame,
  area: Rect,
  loading_state: &LoadingState,
  current_feed: Option<&str>,
  theme: &Theme,
) {
  let (border_style, status_line) = if loading_state.is_loading {
    let spinner = loading_state.spinner_frame();
    let text = if let Some(feed_name) = current_feed {
      let display_name = if feed_name.len() > 28 {
        let truncated: String = feed_name.chars().take(25).collect();
        format!("{}...", truncated)
      } else {
        feed_name.to_string()
      };
      format!(" {} Fetching: {} ", spinner, display_name)
    } else {
      let elapsed = loading_state.elapsed_secs();
      if elapsed > 0 {
        format!(" {} Loading... ({}s) ", spinner, elapsed)
      } else {
        format!(" {} Loading... ", spinner)
      }
    };
    let style = Style::new().fg(theme.loading_border);
    (style, Line::from(Span::styled(text, style)))
  } else {
    let done_style = Style::new().fg(theme.loading_done_border);
    let skip_style = Style::new().fg(Color::Yellow);
    let n_skipped = loading_state.skipped_feeds.len();

    let main_text = if loading_state.is_initial_load {
      format!(" ✓ {} feeds loaded", loading_state.cached_feed_count)
    } else {
      match loading_state.updated_feeds.len() {
        0 => " ✓ Updated".to_string(),
        1 => format!(" ✓ {} updated", loading_state.updated_feeds[0]),
        n => format!(" ✓ {} feeds updated", n),
      }
    };

    let line = if n_skipped > 0 {
      Line::from(vec![
        Span::styled(main_text, done_style),
        Span::styled(format!(", {} skipped ", n_skipped), skip_style),
      ])
    } else {
      Line::from(Span::styled(format!("{} ", main_text), done_style))
    };
    (done_style, line)
  };

  let text_width: usize = status_line.spans.iter().map(|s| s.content.len()).sum();
  let popup_width = (text_width as u16 + 2).min(area.width.saturating_sub(2));
  let popup_height = 3u16;
  let popup_x = area.x + area.width.saturating_sub(popup_width + 1);
  let popup_y = area.y + 1;

  let popup_area = Rect {
    x: popup_x,
    y: popup_y,
    width: popup_width,
    height: popup_height,
  };

  Clear.render(popup_area, frame.buffer_mut());

  let popup = Paragraph::new(status_line).block(
    Block::default()
      .borders(Borders::ALL)
      .border_style(border_style)
      .border_set(border::PLAIN),
  );

  popup.render(popup_area, frame.buffer_mut());
}

pub fn render_confirm_popup(frame: &mut Frame, area: Rect, message: &str, theme: &Theme) {
  let prompt = " (y)es / (n)o ";
  let content_width = (message.len().max(prompt.len()) + 4) as u16;
  let popup_width = content_width.min(area.width.saturating_sub(4));
  let popup_height = 5u16;

  let popup_area = Rect {
    x: area.x + (area.width.saturating_sub(popup_width)) / 2,
    y: area.y + (area.height.saturating_sub(popup_height)) / 2,
    width: popup_width,
    height: popup_height,
  };

  Clear.render(popup_area, frame.buffer_mut());

  let text = vec![
    Line::from(message).fg(theme.confirm_message),
    Line::from(""),
    Line::from(prompt).style(theme.title_style()),
  ];

  let block = Block::default()
    .title(Span::styled(" Confirm ", theme.title_style()))
    .borders(Borders::ALL)
    .border_style(Style::new().fg(theme.confirm))
    .border_set(border::PLAIN);

  let popup = Paragraph::new(text)
    .block(block)
    .alignment(Alignment::Center);

  popup.render(popup_area, frame.buffer_mut());
}

pub fn render_add_feed_popup(frame: &mut Frame, area: Rect, form: &mut AddFeedForm, theme: &Theme) {
  let popup_width = 60u16.min(area.width.saturating_sub(4));
  let popup_height = 14u16;

  let popup_area = Rect {
    x: area.x + (area.width.saturating_sub(popup_width)) / 2,
    y: area.y + (area.height.saturating_sub(popup_height)) / 2,
    width: popup_width,
    height: popup_height,
  };

  Clear.render(popup_area, frame.buffer_mut());

  let focused_style = Style::default().fg(theme.highlight_fg);
  let label_style = Style::default().bold();
  let hint_style = Style::default().fg(theme.count);

  let title = if form.is_editing() {
    " Edit Feed "
  } else {
    " Add Feed "
  };
  let block = Block::default()
    .title(Span::styled(title, theme.title_style()))
    .borders(Borders::ALL)
    .border_style(Style::default().fg(theme.confirm))
    .border_set(border::PLAIN);

  // Ask the block itself where its content area starts — same technique
  // render_save_popup uses to keep the cursor position in sync with layout.
  let inner_area = block.inner(popup_area);
  let value_indent = 2u16;
  let value_width = (inner_area.width as usize).saturating_sub(value_indent as usize);

  let field_line = |label: &'static str,
                    input: &mut TextInput,
                    focused: bool,
                    hint: &'static str|
   -> (Line<'static>, Line<'static>, u16) {
    let (visible, cursor_col) = if focused {
      input.visible_window(value_width)
    } else {
      (input.value.clone(), 0)
    };
    let value_display = if input.value.is_empty() && !focused {
      hint.to_string()
    } else {
      visible
    };
    let value_style = if focused {
      focused_style
    } else if input.value.is_empty() {
      hint_style
    } else {
      Style::default()
    };
    (
      Line::from(Span::styled(format!(" {}", label), label_style)),
      Line::from(vec![
        Span::raw("  "),
        Span::styled(value_display, value_style),
      ]),
      cursor_col,
    )
  };

  let (url_label, url_val, url_cursor) = field_line(
    "URL *",
    &mut form.url,
    form.focus == AddFeedField::Url,
    "https://example.com/feed.xml",
  );
  let (name_label, name_val, name_cursor) = field_line(
    "Name",
    &mut form.name,
    form.focus == AddFeedField::Name,
    "(optional)",
  );
  let (tags_label, tags_val, tags_cursor) = field_line(
    "Tags",
    &mut form.tags,
    form.focus == AddFeedField::Tags,
    "comma-separated, optional",
  );
  let (refresh_label, refresh_val, refresh_cursor) = field_line(
    "Refresh",
    &mut form.refresh,
    form.focus == AddFeedField::Refresh,
    "1h / 3d / 1w (optional)",
  );

  let mut lines = vec![
    url_label,
    url_val,
    name_label,
    name_val,
    tags_label,
    tags_val,
    refresh_label,
    refresh_val,
    Line::from(""),
  ];

  if let Some(ref err) = form.error {
    lines.push(Line::from(Span::styled(
      format!(" ✗ {}", err),
      Style::default().fg(theme.error_title),
    )));
  } else {
    let hint = if form.is_editing() {
      " Tab: next field  Enter: save  Esc: cancel"
    } else {
      " Tab: next field  Enter: add  Esc: cancel"
    };
    lines.push(Line::from(Span::styled(hint, hint_style)));
  }

  let popup = Paragraph::new(lines).block(block);
  popup.render(popup_area, frame.buffer_mut());

  // Position the real terminal cursor over whichever field is focused, the
  // same way render_save_popup does — it moves with Left/Right and blinks
  // using the terminal's own cursor blink.
  let (focused_row, focused_cursor_col) = match form.focus {
    AddFeedField::Url => (1u16, url_cursor),
    AddFeedField::Name => (3u16, name_cursor),
    AddFeedField::Tags => (5u16, tags_cursor),
    AddFeedField::Refresh => (7u16, refresh_cursor),
  };
  let cursor_x = inner_area.x + value_indent + focused_cursor_col;
  let cursor_y = inner_area.y + focused_row;
  frame.set_cursor_position((cursor_x, cursor_y));
}

pub fn render_save_popup(frame: &mut Frame, area: Rect, form: &mut SaveEntryForm, theme: &Theme) {
  let popup_width = 72u16.min(area.width.saturating_sub(4));
  let popup_height = 6u16;
  let horizontal_padding = 2u16;

  let popup_area = Rect {
    x: area.x + (area.width.saturating_sub(popup_width)) / 2,
    y: area.y + (area.height.saturating_sub(popup_height)) / 2,
    width: popup_width,
    height: popup_height,
  };

  Clear.render(popup_area, frame.buffer_mut());

  let input_style = Style::default().bg(theme.highlight_bg);

  let block = Block::default()
    .title(Span::styled(" Save Entry ", theme.title_style()))
    .title_bottom(Span::styled(
      " <Enter> save  <Esc> cancel ",
      Style::default(),
    ))
    .borders(Borders::ALL)
    .border_style(Style::default().fg(theme.confirm))
    .border_set(border::PLAIN)
    .padding(Padding::new(horizontal_padding, horizontal_padding, 1, 0));

  // Ask the block itself where its content area starts, rather than
  // re-deriving border/padding offsets by hand — that duplication is what
  // let the cursor position drift out of sync with the actual layout.
  let inner_area = block.inner(popup_area);

  // Clamp the input to the field's width, scrolling just enough to keep the
  // cursor visible (accounting for double-width characters like CJK, which
  // is what threw off a fixed char-count cursor position before). Then pad
  // with spaces so the alt background fills the whole line, making it read
  // as an input field rather than plain rendered text.
  let (visible, cursor_col) = form.visible_window(inner_area.width as usize);
  let visible_width = unicode_width::UnicodeWidthStr::width(visible.as_str());
  let input_padded = format!(
    "{}{}",
    visible,
    " ".repeat((inner_area.width as usize).saturating_sub(visible_width))
  );

  let third_line = match &form.error {
    Some(err) => Line::from(Span::styled(
      format!("✗ {}", err),
      Style::default().fg(theme.error_title),
    )),
    None => Line::from(""),
  };

  let lines = vec![
    Line::from("Where would you like to save the entry?"),
    Line::from(Span::styled(input_padded, input_style)),
    third_line,
  ];

  let popup = Paragraph::new(lines).block(block);
  popup.render(popup_area, frame.buffer_mut());

  // Position the real terminal cursor over the input field (the second
  // content line, after the label) so it moves with the left/right keys and
  // blinks using the terminal's own cursor blink — no manual animation timer
  // needed.
  let cursor_x = inner_area.x + cursor_col;
  let cursor_y = inner_area.y + 1;
  frame.set_cursor_position((cursor_x, cursor_y));
}

#[cfg(test)]
mod tests {
  use super::*;

  fn test_theme() -> Theme {
    Theme::default()
  }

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

  // ─── format_entry_date tests ─────────────────────────────────────────────

  #[test]
  fn test_format_entry_date_rfc3339() {
    let result = format_entry_date(Some("2024-01-15T10:30:00+00:00"));
    assert_eq!(result, "15 Jan");
  }

  #[test]
  fn test_format_entry_date_rfc2822() {
    let result = format_entry_date(Some("Mon, 15 Jan 2024 10:30:00 +0000"));
    assert_eq!(result, "15 Jan");
  }

  #[test]
  fn test_format_entry_date_iso_date() {
    let result = format_entry_date(Some("2024-01-15"));
    assert_eq!(result, "15 Jan");
  }

  #[test]
  fn test_format_entry_date_dd_mm_yyyy() {
    let result = format_entry_date(Some("15/01/2024"));
    assert_eq!(result, "15 Jan");
  }

  #[test]
  fn test_format_entry_date_mm_dd_yyyy() {
    let result = format_entry_date(Some("01/15/2024"));
    assert_eq!(result, "15 Jan");
  }

  #[test]
  fn test_format_entry_date_none() {
    let result = format_entry_date(None);
    assert_eq!(result, "     ");
  }

  #[test]
  fn test_format_entry_date_empty() {
    let result = format_entry_date(Some(""));
    assert_eq!(result, "     ");
  }

  #[test]
  fn test_format_entry_date_invalid() {
    let result = format_entry_date(Some("not a date"));
    assert_eq!(result, "     ");
  }

  // ─── entry_column_widths tests ───────────────────────────────────────────

  #[test]
  fn test_entry_column_widths_no_query() {
    let widths = entry_column_widths(false, 0);
    assert_eq!(widths.len(), 2);
    assert_eq!(widths[0], Constraint::Length(DATE_COL_WIDTH));
  }

  #[test]
  fn test_entry_column_widths_query() {
    let widths = entry_column_widths(true, 15);
    assert_eq!(widths.len(), 3);
    assert_eq!(widths[0], Constraint::Length(DATE_COL_WIDTH));
    assert_eq!(widths[1], Constraint::Length(15));
  }

  #[test]
  fn test_entry_column_widths_query_zero_source() {
    // Query with zero source width falls back to non-query layout
    let widths = entry_column_widths(true, 0);
    assert_eq!(widths.len(), 2);
  }

  // ─── build_entry_rows tests ──────────────────────────────────────────────

  // ─── truncate_feed_title tests ───────────────────────────────────────────

  #[test]
  fn test_truncate_feed_title_fits() {
    assert_eq!(truncate_feed_title("Short", 10), "Short");
  }

  #[test]
  fn test_truncate_feed_title_exact() {
    assert_eq!(truncate_feed_title("12345", 5), "12345");
  }

  #[test]
  fn test_truncate_feed_title_too_long() {
    assert_eq!(truncate_feed_title("Jeff Geerling", 9), "Jeff Gee…");
  }

  #[test]
  fn test_truncate_feed_title_max_one() {
    assert_eq!(truncate_feed_title("Hello", 1), "…");
  }

  #[test]
  fn test_truncate_feed_title_zero() {
    // zero is treated as ≤1, returns ellipsis
    assert_eq!(truncate_feed_title("Hello", 0), "…");
  }

  // ─── compute_source_cap tests ────────────────────────────────────────────

  #[test]
  fn test_compute_source_cap_narrow_terminal() {
    // area_width=40: avail = 40 - 2 - 6 - 4 = 28; cap = 28/3 = 9
    let cap = compute_source_cap(40, 30);
    assert_eq!(cap, 9);
  }

  #[test]
  fn test_compute_source_cap_wide_terminal() {
    // area_width=120: avail = 120 - 2 - 6 - 4 = 108; cap = 108/3 = 36
    // raw_max=15 < 36, so result is 15
    let cap = compute_source_cap(120, 15);
    assert_eq!(cap, 15);
  }

  #[test]
  fn test_compute_source_cap_minimum() {
    // Very narrow terminal: minimum 8
    let cap = compute_source_cap(10, 20);
    assert_eq!(cap, 8);
  }

  #[test]
  fn test_compute_source_cap_hard_max() {
    // Wide terminal, long feed name: hard-capped at 15 even though
    // avail/3 and raw_max would both allow more.
    let cap = compute_source_cap(200, 30);
    assert_eq!(cap, 15);
  }

  // ─── build_entry_rows tests ──────────────────────────────────────────────

  #[test]
  fn test_build_entry_rows_regular_feed() {
    let feeds = vec![make_feed(
      "https://example.com/rss",
      "Feed",
      vec![
        make_entry("Post 1", Some("2024-01-01T00:00:00Z"), false),
        make_entry("Post 2", Some("2024-02-01T00:00:00Z"), true),
      ],
    )];
    let display = vec![DisplayFeed::Regular(0)];

    let (rows, is_query, source_width) = build_entry_rows(
      &display,
      &feeds,
      0,
      false,
      false,
      false,
      "",
      &[],
      80,
      &HashSet::new(),
      &test_theme(),
    );
    assert_eq!(rows.len(), 2);
    assert!(!is_query);
    assert_eq!(source_width, 0);
  }

  #[test]
  fn test_build_entry_rows_hide_read() {
    let feeds = vec![make_feed(
      "https://example.com/rss",
      "Feed",
      vec![
        make_entry("Unread Post", None, false),
        make_entry("Read Post", None, true),
      ],
    )];
    let display = vec![DisplayFeed::Regular(0)];

    let (rows, _, _) = build_entry_rows(
      &display,
      &feeds,
      0,
      true,
      false,
      false,
      "",
      &[],
      80,
      &HashSet::new(),
      &test_theme(),
    );
    assert_eq!(rows.len(), 1); // Only unread entry
  }

  #[test]
  fn test_build_entry_rows_empty_feed() {
    let feeds = vec![make_feed("https://example.com/rss", "Feed", vec![])];
    let display = vec![DisplayFeed::Regular(0)];

    let (rows, is_query, _) = build_entry_rows(
      &display,
      &feeds,
      0,
      false,
      false,
      false,
      "",
      &[],
      80,
      &HashSet::new(),
      &test_theme(),
    );
    assert_eq!(rows.len(), 1); // "No entries" placeholder
    assert!(!is_query);
  }

  #[test]
  fn test_build_entry_rows_query_feed() {
    let feeds = vec![make_feed(
      "https://example.com/rss",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];

    let mut query_entry = make_entry("Post 1", None, false);
    query_entry.feed_title = Some("Feed A".to_string());
    let display = vec![DisplayFeed::Query {
      name: "All Blogs".to_string(),
      entries: vec![query_entry],
    }];

    let (rows, is_query, source_width) = build_entry_rows(
      &display,
      &feeds,
      0,
      false,
      false,
      false,
      "",
      &[],
      80,
      &HashSet::new(),
      &test_theme(),
    );
    assert_eq!(rows.len(), 1);
    assert!(is_query);
    assert!(source_width > 0);
  }

  #[test]
  fn test_build_entry_rows_query_feed_compact_mode() {
    let feeds = vec![make_feed(
      "https://example.com/rss",
      "Feed A",
      vec![make_entry("Post 1", None, false)],
    )];

    let mut query_entry = make_entry("Post 1", None, false);
    query_entry.feed_title = Some("Feed A".to_string());
    let display = vec![DisplayFeed::Query {
      name: "All Blogs".to_string(),
      entries: vec![query_entry],
    }];

    let (rows, is_query, source_width) = build_entry_rows(
      &display,
      &feeds,
      0,
      false,
      true,
      false,
      "",
      &[],
      80,
      &HashSet::new(),
      &test_theme(),
    );
    assert_eq!(rows.len(), 1);
    assert!(!is_query); // compact mode drops the source column even for query feeds
    assert_eq!(source_width, 0);
    assert_eq!(entry_column_widths(is_query, source_width).len(), 2);
  }

  #[test]
  fn test_build_entry_rows_query_feed_narrow_terminal() {
    // On a narrow terminal (40 cols), the source_col_width should be capped.
    // avail = 40 - 2 - 6 - 4 = 28; cap = 28/3 = 9
    let feeds: Vec<Feed> = vec![];
    let mut query_entry = make_entry("Post 1", None, false);
    query_entry.feed_title = Some("A Very Long Feed Name Indeed".to_string()); // 28 chars
    let display = vec![DisplayFeed::Query {
      name: "All".to_string(),
      entries: vec![query_entry],
    }];

    let (_, is_query, source_col_width) = build_entry_rows(
      &display,
      &feeds,
      0,
      false,
      false,
      false,
      "",
      &[],
      40,
      &HashSet::new(),
      &test_theme(),
    );
    assert!(is_query);
    assert_eq!(source_col_width, 9); // capped, not raw 28
  }

  #[test]
  fn test_build_entry_rows_out_of_bounds() {
    let feeds: Vec<Feed> = vec![];
    let display: Vec<DisplayFeed> = vec![];

    let (rows, is_query, _) = build_entry_rows(
      &display,
      &feeds,
      5,
      false,
      false,
      false,
      "",
      &[],
      80,
      &HashSet::new(),
      &test_theme(),
    );
    assert!(rows.is_empty());
    assert!(!is_query);
  }

  #[test]
  fn test_build_entry_rows_all_read_hidden() {
    let feeds = vec![make_feed(
      "https://example.com/rss",
      "Feed",
      vec![
        make_entry("Read 1", None, true),
        make_entry("Read 2", None, true),
      ],
    )];
    let display = vec![DisplayFeed::Regular(0)];

    let (rows, _, _) = build_entry_rows(
      &display,
      &feeds,
      0,
      true,
      false,
      false,
      "",
      &[],
      80,
      &HashSet::new(),
      &test_theme(),
    );
    // When all entries are read and hide_read is on, should show "No entries"
    assert_eq!(rows.len(), 1);
  }
}
