use crate::theme::Theme;
use ratatui::{
  prelude::*,
  symbols::border,
  widgets::{
    Block, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation, ScrollbarState,
    StatefulWidget, Table, TableState, Widget,
  },
};

/// One row of the image list popup.
pub struct ImageListItem {
  /// Alt text, file name, or a description of an inline image.
  pub label: String,
  /// Short load state: "loading", "failed", "SVG", "GIF, 12 frames", ...
  pub status: String,
}

fn build_rows<'a>(items: &'a [ImageListItem], theme: &Theme) -> Vec<Row<'a>> {
  items
    .iter()
    .enumerate()
    .map(|(i, item)| {
      Row::new(vec![
        Cell::from(format!(" {}:", i + 1)).style(Style::default().fg(theme.link_index)),
        Cell::from(item.label.as_str()).style(Style::default().fg(theme.link_url)),
        Cell::from(item.status.as_str()).style(Style::default().dim()),
      ])
    })
    .collect()
}

/// Render a centered, scrollable list of the entry's images.
pub fn render_images_popup(
  frame: &mut Frame,
  area: Rect,
  items: &[ImageListItem],
  selected: &mut usize,
  scroll: &mut usize,
  show_scrollbar: bool,
  theme: &Theme,
) {
  let popup_width = area.width.saturating_sub(8).min(90);
  let popup_height = area.height.saturating_sub(6).min(30);
  let popup_area = Rect {
    x: area.x + (area.width.saturating_sub(popup_width)) / 2,
    y: area.y + (area.height.saturating_sub(popup_height)) / 2,
    width: popup_width,
    height: popup_height,
  };

  Clear.render(popup_area, frame.buffer_mut());

  *selected = (*selected).min(items.len().saturating_sub(1));

  let block = Block::default()
    .title(Span::styled(" Images ", theme.title_style()))
    .title_bottom(Span::styled(
      " <Esc/Z> close  <Enter/o> open  <z> view  <y> yank ",
      Style::default().fg(Color::Gray),
    ))
    .borders(Borders::ALL)
    .border_style(Style::new().fg(theme.links_border))
    .border_set(border::PLAIN);

  if items.is_empty() {
    let inner_area = block.inner(popup_area);
    block.render(popup_area, frame.buffer_mut());
    Paragraph::new("No images in this entry")
      .alignment(Alignment::Center)
      .style(Style::default().dim())
      .render(inner_area, frame.buffer_mut());
    return;
  }

  let rows = build_rows(items, theme);
  let row_count = rows.len();
  let idx_width = format!("{}", items.len()).len() as u16 + 2;
  let status_width = items
    .iter()
    .map(|i| i.status.chars().count())
    .max()
    .unwrap_or(0)
    .min(24) as u16;
  let widths = [
    Constraint::Length(idx_width),
    Constraint::Min(10),
    Constraint::Length(status_width),
  ];

  let table = Table::new(rows, widths)
    .block(block)
    .column_spacing(1)
    .row_highlight_style(theme.row_highlight_bold_style());
  let mut table_state = TableState::default().with_selected(Some(*selected));
  StatefulWidget::render(table, popup_area, frame.buffer_mut(), &mut table_state);

  let inner_height = Block::default()
    .borders(Borders::ALL)
    .inner(popup_area)
    .height as usize;
  if row_count > inner_height && show_scrollbar {
    let max_scroll = row_count.saturating_sub(inner_height);
    *scroll = (*scroll).min(max_scroll);
    let scrollbar_area = Rect {
      x: popup_area.x + popup_area.width.saturating_sub(1),
      y: popup_area.y + 1,
      width: 1,
      height: popup_area.height.saturating_sub(2),
    };
    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
      .begin_symbol(Some("▲"))
      .end_symbol(Some("▼"));
    let mut scrollbar_state = ScrollbarState::new(max_scroll + 1).position(*selected);
    scrollbar.render(scrollbar_area, frame.buffer_mut(), &mut scrollbar_state);
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn rows_match_items() {
    let items = vec![
      ImageListItem {
        label: "diagram".into(),
        status: "SVG".into(),
      },
      ImageListItem {
        label: "inline SVG (2 KB)".into(),
        status: "loading".into(),
      },
    ];
    assert_eq!(build_rows(&items, &Theme::default()).len(), 2);
  }
}
