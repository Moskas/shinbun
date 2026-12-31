use super::feeds_list_view::render_input_line;
use crate::app::{search::fuzzy_score_lowered_pattern, TextInput};
use crate::theme::Theme;
use ratatui::{
  prelude::*,
  symbols::border,
  widgets::{
    Block, Borders, Clear, Padding, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
    StatefulWidget, Widget,
  },
};

/// Keybindings of one screen or popup, as `(key, description)` pairs.
struct Section {
  title: &'static str,
  binds: &'static [(&'static str, &'static str)],
}

const SECTIONS: &[Section] = &[
  Section {
    title: "Global",
    binds: &[
      ("?", "toggle this help (/: search it)"),
      ("q", "quit"),
      ("j/k", "move down / up (arrows)"),
      ("l/h", "open / go back (Enter, Backspace, arrows)"),
      ("gg/G", "go to top / bottom (Home/End)"),
      ("Ctrl+d/u", "half page down / up (PgDn/PgUp)"),
      ("r/R", "refresh selected feed / all feeds"),
      ("A", "mark feed as read (with confirmation)"),
      ("u", "hide / show read entries"),
      ("i", "toggle image rendering"),
      ("c", "toggle compact mode"),
      ("e", "show feed errors (d: dismiss them)"),
    ],
  },
  Section {
    title: "Feed and Tag Lists",
    binds: &[
      ("t", "switch between feeds and tags"),
      ("F", "show favourites"),
      ("a", "add feed"),
      ("E", "edit selected feed"),
      ("s", "query entries"),
      ("/", "fuzzy search"),
      ("Ctrl+z", "undo last delete"),
    ],
  },
  Section {
    title: "Entry List",
    binds: &[
      ("Space", "mark entry for m, f and D"),
      ("V", "mark / unmark all entries"),
      ("Esc", "clear marks"),
      ("m", "toggle read / unread"),
      ("f", "toggle favourite"),
      ("D", "delete (with confirmation)"),
      ("Ctrl+z", "undo last delete"),
      ("o", "open in browser"),
      ("p", "play media attachment"),
      ("y", "copy link"),
      ("s", "query entries, or refine the open query"),
      ("/", "fuzzy search"),
    ],
  },
  Section {
    title: "Entry View",
    binds: &[
      ("J/K", "next / previous entry"),
      ("t", "table of contents"),
      ("L", "list links"),
      ("z", "view images full screen"),
      ("Z", "list images"),
      ("m", "toggle read / unread"),
      ("f", "toggle favourite"),
      ("D", "delete (with confirmation)"),
      ("o", "open in browser"),
      ("p", "play media attachment"),
      ("y", "copy link"),
      ("s", "save as markdown file"),
    ],
  },
  Section {
    title: "Image Viewer",
    binds: &[
      ("n/p", "next / previous image"),
      ("+/-", "zoom in / out"),
      ("hjkl", "pan"),
      ("0", "fit to screen"),
      ("o", "open externally"),
      ("Esc", "close"),
    ],
  },
  Section {
    title: "Search",
    binds: &[
      ("Tab", "next match (Ctrl+n)"),
      ("Shift+Tab", "previous match (Ctrl+p)"),
      ("Enter", "keep selection and close"),
    ],
  },
  Section {
    title: "Query Terms",
    binds: &[
      ("+tag", "feed has the tag (-tag: does not)"),
      ("+unread", "unread entries (-unread: read)"),
      ("+starred", "favourites (-starred: the rest)"),
      ("@2w", "newer than 2 weeks (h, d, w, m, y)"),
      ("word", "title contains word (!word: does not)"),
    ],
  },
];

/// Width of the key column, including the gap before the description.
const KEY_COL_WIDTH: usize = 10;
/// Indentation of keys below their section title.
const INDENT: usize = 2;
/// Fits the longest description on one line.
const MAX_POPUP_WIDTH: u16 = 62;

/// Search state of the help popup.
pub struct HelpSearch<'a> {
  pub query: &'a TextInput,
  /// Whether the query is still being typed.
  pub active: bool,
}

type Bind = (&'static str, &'static str);

/// Score how well a binding matches all `words` (lowercased); lower is better.
/// Each word may match the key, the description or the section title.
fn match_score(section: &Section, (key, description): Bind, words: &[&str]) -> Option<u32> {
  let score = |word: &str| {
    // Split `j/k` so that either key counts as an exact match.
    key
      .split('/')
      .chain([key, description, section.title])
      .filter_map(|text| fuzzy_score_lowered_pattern(text, word))
      .min()
  };
  words
    .iter()
    .try_fold(0, |worst, word| Some(score(word)?.max(worst)))
}

/// Sections with only the bindings that match `query`, leaving out empty ones.
///
/// Only the best matching tier is kept: letters scattered over a description
/// are worth showing when nothing better matches, and noise otherwise.
fn filter_sections(query: &str) -> Vec<(&'static str, Vec<Bind>)> {
  let query = query.to_lowercase();
  let words: Vec<&str> = query.split_whitespace().collect();
  let scored = || {
    SECTIONS.iter().map(|section| {
      let binds = section.binds.iter();
      let scored = binds.filter_map(|&bind| Some((match_score(section, bind, &words)?, bind)));
      (section.title, scored)
    })
  };
  let best = scored().flat_map(|(_, binds)| binds).map(|(s, _)| s).min();
  scored()
    .map(|(title, binds)| {
      let kept = binds.filter(|(score, _)| Some(*score) == best);
      (title, kept.map(|(_, bind)| bind).collect::<Vec<_>>())
    })
    .filter(|(_, binds)| !binds.is_empty())
    .collect()
}

/// Build the help text, one `Line` per screen row at the given width.
fn build_help_content(theme: &Theme, width: usize, query: &str) -> Vec<Line<'static>> {
  let section_style = Style::default().bold().fg(theme.help_section);
  let key_style = Style::default().bold().fg(theme.help_key);
  let text_col = INDENT + KEY_COL_WIDTH;

  let mut lines = Vec::new();
  let sections = filter_sections(query);
  if sections.is_empty() {
    return vec![Line::from(""), Line::from("No matching keybindings")];
  }
  for (title, binds) in sections {
    lines.push(Line::from(""));
    lines.push(Line::styled(title, section_style));
    for (key, description) in binds {
      for (i, text) in wrap(description, width.saturating_sub(text_col))
        .into_iter()
        .enumerate()
      {
        let key = if i == 0 { key } else { "" };
        lines.push(Line::from(vec![
          Span::styled(format!("{:INDENT$}{key:<KEY_COL_WIDTH$}", ""), key_style),
          Span::raw(text),
        ]));
      }
    }
  }
  lines.push(Line::from(""));
  lines
}

/// Break `text` at spaces into rows of at most `width` characters. Done here
/// rather than by `Paragraph`, which would continue long descriptions below
/// the key column and make the number of rows unknown to the scroll limit.
fn wrap(text: &str, width: usize) -> Vec<String> {
  let mut rows = vec![String::new()];
  for word in text.split(' ') {
    let row = rows.last_mut().expect("rows is never empty");
    if row.is_empty() {
      row.push_str(word);
    } else if row.len() + 1 + word.len() <= width {
      row.push(' ');
      row.push_str(word);
    } else {
      rows.push(word.to_string());
    }
  }
  rows
}

/// Render a centered, scrollable help popup.
pub fn render_help_popup(
  frame: &mut Frame,
  area: Rect,
  scroll: &mut usize,
  search: HelpSearch,
  show_scrollbar: bool,
  theme: &Theme,
) {
  let popup_width = area.width.saturating_sub(4).min(MAX_POPUP_WIDTH);
  let popup_height = (area.height * 4 / 5).max(area.height.min(10));

  let popup_area = Rect {
    x: area.x + (area.width - popup_width) / 2,
    y: area.y + (area.height - popup_height) / 2,
    width: popup_width,
    height: popup_height,
  };

  Clear.render(popup_area, frame.buffer_mut());

  let block = Block::default()
    .title(Span::styled(" Keybindings ", theme.title_style()))
    .title_bottom(if search.active {
      " <Enter> keep results  <Esc> clear ".dim()
    } else {
      " </> search  <j/k> scroll  any other key closes ".dim()
    })
    .borders(Borders::ALL)
    .border_style(Style::new().fg(theme.help_border))
    .border_set(border::PLAIN)
    .padding(Padding::horizontal(2));

  let show_search = search.active || !search.query.is_empty();
  let [inner, search_area] =
    Layout::vertical([Constraint::Min(0), Constraint::Length(show_search.into())])
      .areas(block.inner(popup_area));
  block.render(popup_area, frame.buffer_mut());

  let inner_height = inner.height as usize;
  let content = build_help_content(theme, inner.width as usize, search.query);
  let max_scroll = content.len().saturating_sub(inner_height);
  *scroll = (*scroll).min(max_scroll);

  Paragraph::new(content)
    .scroll((*scroll as u16, 0))
    .render(inner, frame.buffer_mut());

  if search.active {
    let (value, cursor) = (&search.query.value, search.query.cursor);
    render_input_line(
      frame,
      search_area,
      "/ ",
      value,
      cursor,
      Span::raw(""),
      theme,
    );
  } else if show_search {
    Line::from(format!("/ {}", search.query.value))
      .style(Style::default().fg(theme.search_info))
      .render(search_area, frame.buffer_mut());
  }

  // Scrollbar when content overflows
  if max_scroll > 0 && show_scrollbar {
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

#[cfg(test)]
mod tests {
  use super::*;
  use ratatui::{backend::TestBackend, Terminal};

  fn draw(width: u16, height: u16, scroll: &mut usize) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
      .draw(|f| {
        let search = HelpSearch {
          query: &TextInput::default(),
          active: false,
        };
        render_help_popup(f, f.area(), scroll, search, true, &Theme::default());
      })
      .unwrap();
    terminal.backend().to_string()
  }

  fn rows(width: usize) -> Vec<String> {
    build_help_content(&Theme::default(), width, "")
      .iter()
      .map(|line| line.to_string())
      .collect()
  }

  #[test]
  fn test_keys_fit_their_column() {
    for (key, _) in SECTIONS.iter().flat_map(|s| s.binds) {
      assert!(key.len() < KEY_COL_WIDTH, "{key}");
    }
  }

  #[test]
  fn test_nothing_wraps_at_full_width() {
    let binds: usize = SECTIONS.iter().map(|s| s.binds.len()).sum();
    // Borders and padding take 6 columns; each section adds a title and a gap.
    let rows = rows(MAX_POPUP_WIDTH as usize - 6);
    assert_eq!(rows.len(), binds + 2 * SECTIONS.len() + 1);
  }

  #[test]
  fn test_wrapped_descriptions_stay_in_their_column() {
    let rows = rows(31);
    assert!(rows.iter().all(|row| row.len() <= 31), "{rows:#?}");
    let first = rows.iter().position(|r| r.starts_with("  A ")).unwrap();
    assert_eq!(rows[first], "  A         mark feed as read");
    assert_eq!(rows[first + 1], "            (with confirmation)");
  }

  #[test]
  fn test_last_binding_is_reachable_at_any_size() {
    for (width, height) in [(120, 50), (80, 24), (36, 12)] {
      let mut scroll = usize::MAX;
      let screen = draw(width, height, &mut scroll);
      assert!(screen.contains("word  "), "{width}x{height}\n{screen}");
      assert!(!screen.contains("Global"));
    }
  }

  #[test]
  fn test_tiny_terminal_does_not_panic() {
    for (width, height) in [(1, 1), (5, 3), (12, 2)] {
      draw(width, height, &mut 0);
    }
  }

  /// `(section, key)` of everything a query finds.
  fn found(query: &str) -> Vec<(&'static str, &'static str)> {
    filter_sections(query)
      .into_iter()
      .flat_map(|(title, binds)| binds.into_iter().map(move |(key, _)| (title, key)))
      .collect()
  }

  #[test]
  fn test_search_finds_descriptions_across_sections() {
    let expected = [("Entry List", "f"), ("Entry View", "f")];
    assert_eq!(found("toggle favourite"), expected);
    assert_eq!(found("FAVOURITE toggle"), expected);
  }

  #[test]
  fn test_search_finds_exact_keys() {
    let keys: Vec<&str> = found("k").into_iter().map(|(_, key)| key).collect();
    assert_eq!(keys, ["j/k", "J/K"]);
    assert_eq!(found("/").len(), 2);
  }

  #[test]
  fn test_search_can_name_the_section() {
    assert_eq!(found("viewer zoom"), [("Image Viewer", "+/-")]);
  }

  #[test]
  fn test_search_falls_back_to_scattered_letters() {
    assert!(found("tglfav").contains(&("Entry List", "f")));
    assert!(found("zzzz").is_empty());
    let rows = build_help_content(&Theme::default(), 50, "zzzz");
    assert_eq!(rows[1].to_string(), "No matching keybindings");
  }
}
