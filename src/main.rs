use std::io::{self, Write};
use std::process::{Command, Stdio};

use cloud_tui::app::{Action, App, Kind, PROJECTS};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Tabs, Wrap},
    Frame,
};

fn main() -> io::Result<()> {
    if std::env::args().any(|a| a == "--help" || a == "-h") {
        println!("cloud-tui: read-only synthetic cloud inventory demo\nRun without arguments in an interactive terminal.");
        return Ok(());
    }
    let mut terminal = ratatui::init();
    let result = (|| {
        let mut app = App::default();
        loop {
            terminal.draw(|f| draw(f, &app))?;
            if let Event::Key(key) = event::read()? {
                if matches!(key.kind, KeyEventKind::Release) {
                    continue;
                }
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    break;
                }
                match app.apply(key.code) {
                    Action::Quit => break,
                    Action::Copy(id) => {
                        app.notice = if copy(id).is_ok() {
                            "Copied full ID"
                        } else {
                            "Clipboard unavailable; full ID is in Details"
                        }
                    }
                    Action::None => {}
                }
            }
        }
        Ok(())
    })();
    ratatui::restore();
    result
}

fn copy(id: &str) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let tools: &[(&str, &[&str])] = &[("pbcopy", &[])];
    #[cfg(not(target_os = "macos"))]
    let tools: &[(&str, &[&str])] = &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])];
    for (tool, args) in tools {
        let Ok(mut child) = Command::new(tool)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let written = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(id.as_bytes()).is_ok());
        if child.wait().is_ok_and(|s| s.success()) && written {
            return Ok(());
        }
    }
    Err(io::Error::other("clipboard helper unavailable"))
}

fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.height < 10 || area.width < 42 {
        frame.render_widget(
            Paragraph::new("Cloud TUI demo · enlarge terminal · q quit").wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let [header, tabs, search, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(2),
    ])
    .areas(area);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            " CLOUD TUI ".black().on_cyan().bold(),
            "  MOCK DATA ".yellow().bold(),
            Span::raw(format!("  Project: {} [p]", PROJECTS[app.project])),
        ])),
        header,
    );

    let rows = app.visible();
    frame.render_widget(
        Tabs::new(["1  VM", "2  Bare Metal"])
            .select(usize::from(app.kind == Kind::BareMetal))
            .highlight_style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        tabs,
    );
    let cursor = if app.searching { "▏" } else { "" };
    frame.render_widget(
        Paragraph::new(format!(
            " / Filter: {}{cursor}   ·   {} shown",
            app.query,
            rows.len()
        ))
        .fg(if app.searching {
            Color::Cyan
        } else {
            Color::Gray
        }),
        search,
    );

    let mut list = body;
    let mut side = None;
    if area.width >= 84 {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(57), Constraint::Percentage(43)])
                .areas(body);
        list = left;
        side = Some(right);
    } else if app.detail {
        side = Some(body);
    }

    if list != body || side != Some(body) {
        if rows.is_empty() {
            frame.render_widget(
                Paragraph::new(" No matching resources. Esc clears the filter.")
                    .block(Block::default().borders(Borders::ALL).title(" Inventory "))
                    .wrap(Wrap { trim: true }),
                list,
            );
        } else {
            let table = Table::new(
                rows.iter().map(|r| {
                    Row::new([
                        Cell::from(r.name),
                        Cell::from(r.region),
                        Cell::from(r.status).fg(status_color(r.status)),
                    ])
                }),
                [
                    Constraint::Min(14),
                    Constraint::Length(7),
                    Constraint::Length(13),
                ],
            )
            .header(Row::new(["NAME", "REGION", "STATUS"]).fg(Color::DarkGray))
            .block(Block::default().borders(Borders::ALL).title(" Inventory "))
            .row_highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("› ");
            frame.render_stateful_widget(
                table,
                list,
                &mut TableState::default().with_selected(app.index),
            );
        }
    }

    if let Some(side) = side {
        let text = match app.selected() {
            Some(r) => vec![
                Line::from(r.name.cyan().bold()),
                Line::default(),
                Line::from(format!("Region  {}", r.region)),
                Line::from(vec![
                    Span::raw("Status  "),
                    r.status.fg(status_color(r.status)),
                ]),
                Line::from(format!("IP      {}", r.ip)),
                Line::default(),
                Line::from("Resource ID".dark_gray()),
                Line::from(if app.detail {
                    r.id.to_owned()
                } else {
                    format!("{}…{}", &r.id[..8], &r.id[r.id.len() - 4..])
                }),
                Line::default(),
                Line::from(
                    if app.detail {
                        "Esc closes details"
                    } else {
                        "Enter shows the full ID"
                    }
                    .dark_gray(),
                ),
            ],
            None => vec![Line::from("No selected resource").dark_gray()],
        };
        frame.render_widget(
            Paragraph::new(text).wrap(Wrap { trim: true }).block(
                Block::default().borders(Borders::ALL).title(if app.detail {
                    " Details "
                } else {
                    " Selection "
                }),
            ),
            side,
        );
    }

    let keys = if app.searching {
        " Enter Apply  Esc Clear"
    } else if area.width < 70 {
        " ↑↓  1/2  / filter  p  Enter  y  r  q"
    } else {
        " ↑↓ Select   Enter Details   y Copy ID   p Project   r Refresh   q Quit"
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(app.notice.green()),
            Line::from(keys.gray()),
        ]),
        footer,
    );
}

fn status_color(status: &str) -> Color {
    match status {
        "ACTIVE" => Color::Green,
        "ERROR" => Color::Red,
        "BUILD" | "PROVISIONING" => Color::Yellow,
        _ => Color::Gray,
    }
}
