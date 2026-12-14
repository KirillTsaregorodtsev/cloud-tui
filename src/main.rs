use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cloud_tui::{
    api::{Api, RequestLog},
    app::{Action, App, Kind},
    live::Live,
    options::{self, Launch},
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{
        Block, Borders, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState,
        Tabs, Wrap,
    },
    Frame,
};

fn main() -> io::Result<()> {
    let launch = options::parse(std::env::args().skip(1), |k| std::env::var(k).ok())
        .map_err(io::Error::other)?;
    let (mut app, mut live) = match launch {
        Launch::Help => {
            println!("{}", options::HELP);
            return Ok(());
        }
        Launch::Demo => (App::default(), None),
        Launch::Live { base, key } => (
            App::live(),
            Some(Live::new(Api::new(&base, &key).map_err(io::Error::other)?)),
        ),
    };
    if let Some(live) = &mut live {
        live.load_projects(&mut app);
    }
    let mut terminal = ratatui::init();
    let result = (|| {
        let started = Instant::now();
        loop {
            if let Some(live) = &mut live {
                live.poll(&mut app);
            }
            terminal.draw(|f| draw(f, &app, started.elapsed()))?;
            if !event::poll(Duration::from_millis(150))? {
                continue;
            }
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
                        app.notice = if copy(&id).is_ok() {
                            "Copied full ID"
                        } else {
                            "Clipboard unavailable; full ID is in Details"
                        }
                    }
                    Action::LoadResources => {
                        if let Some(live) = &mut live {
                            live.load_resources(&mut app);
                        }
                    }
                    Action::ReloadProjects => {
                        if let Some(live) = &mut live {
                            live.load_projects(&mut app);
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
            .env_remove("GCLOUD_API_KEY")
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

fn draw(frame: &mut Frame, app: &App, elapsed: Duration) {
    let area = frame.area();
    if area.height < 10 || area.width < 42 {
        frame.render_widget(
            Paragraph::new("Cloud TUI · enlarge terminal · q quit").wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let [header, tabs, body, search, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(2),
    ])
    .areas(area);

    let [title, heartbeat] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(12)]).areas(header);
    let lit = (elapsed.as_millis() / 600) & 1 == 0;
    let api_color = if !app.live {
        Color::DarkGray
    } else if app.api_unexpected_status
        || app.project_error.is_some()
        || app.regions_error
        || app.errors.iter().any(Option::is_some)
    {
        Color::Red
    } else if app.project_loading
        || app.regions_loading
        || app.loading.iter().any(|&loading| loading)
    {
        Color::Yellow
    } else {
        Color::LightGreen
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            "UI ".dark_gray(),
            if lit {
                "●".light_green().bold()
            } else {
                "○".green()
            },
            " API ".dark_gray(),
            "●".fg(api_color).bold(),
            " ".into(),
        ]))
        .right_aligned(),
        heartbeat,
    );
    let selected_project = app.current_project();
    let mut title_spans = vec![" G ".black().on_cyan().bold(), " CLOUD TUI ".cyan().bold()];
    if app.live {
        let client = selected_project
            .and_then(|p| p.client_id)
            .map_or_else(|| "—".to_owned(), |id| id.to_string());
        title_spans.extend([format!("(cid: {client}) ").cyan(), "LIVE".green().bold()]);
    } else {
        title_spans.push("MOCK DATA".yellow().bold());
    }
    let project = selected_project.map_or_else(
        || "Project: — [p]".into(),
        |p| format!("Project: {}({}) [p]", p.name, p.id),
    );
    let mut title_line = Line::from(title_spans);
    let lines =
        if title_line.width() + Line::from(project.as_str()).width() + 2 <= title.width as usize {
            title_line.spans.extend(["  ".into(), Span::raw(project)]);
            vec![title_line]
        } else {
            vec![title_line, Line::from(project)]
        };
    frame.render_widget(Paragraph::new(lines), title);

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

    let (body, log_area) = if app.show_logs && body.height >= 6 {
        let [inventory, logs] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length((body.height / 2).min(10)),
        ])
        .areas(body);
        (inventory, Some(logs))
    } else if app.show_logs {
        (body, Some(body))
    } else {
        (body, None)
    };

    let mut list = body;
    let mut side = None;
    if area.width >= 100 {
        let inventory_width = ((u32::from(area.width) * 57 / 100) as u16).max(68);
        let [left, right] =
            Layout::horizontal([Constraint::Length(inventory_width), Constraint::Min(0)])
                .areas(body);
        list = left;
        side = Some(right);
    } else if app.detail {
        side = Some(body);
    }

    if list != body || side != Some(body) {
        if let Some((hint, is_error)) = app.inventory_hint() {
            frame.render_widget(
                Paragraph::new(hint)
                    .fg(if is_error { Color::Red } else { Color::Gray })
                    .block(Block::default().borders(Borders::ALL).title(" Inventory "))
                    .wrap(Wrap { trim: true }),
                list,
            );
        } else if rows.is_empty() {
            frame.render_widget(
                Paragraph::new(if app.query.is_empty() {
                    " No resources."
                } else {
                    " No matching resources. Esc clears the filter."
                })
                .block(Block::default().borders(Borders::ALL).title(" Inventory "))
                .wrap(Wrap { trim: true }),
                list,
            );
        } else {
            let wide = list.width >= 68;
            let mut widths = vec![Constraint::Min(9), Constraint::Length(6)];
            let mut headers = vec!["NAME", "REGION"];
            if wide {
                widths.push(Constraint::Length(13));
                headers.push("KEYSTONE NAME");
            }
            widths.push(Constraint::Length(if wide { 11 } else { 13 }));
            headers.push("STATUS");
            if wide {
                widths.push(Constraint::Length(20));
                headers.push("CREATED AT");
            }
            let table = Table::new(
                rows.iter().map(|r| {
                    let mut cells =
                        vec![Cell::from(r.name.as_ref()), Cell::from(r.region.as_ref())];
                    if wide {
                        cells.push(Cell::from(app.keystone_name(r)));
                    }
                    cells.push(Cell::from(r.status.as_ref()).fg(status_color(&r.status)));
                    if wide {
                        cells.push(Cell::from(r.created_at.replacen('T', " ", 1)));
                    }
                    Row::new(cells)
                }),
                widths,
            )
            .header(Row::new(headers).fg(Color::DarkGray))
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
                Line::from(r.name.as_ref().cyan().bold()),
                Line::default(),
                Line::from(format!("Region  {}", r.region)),
                Line::from(format!("Keystone  {}", app.keystone_name(r))),
                Line::from(vec![
                    Span::raw("Status  "),
                    r.status.as_ref().fg(status_color(&r.status)),
                ]),
                Line::from(format!("Created  {}", r.created_at)),
                Line::from(format!("IP      {}", r.ip)),
                Line::default(),
                Line::from("Resource ID".dark_gray()),
                Line::from(if app.detail {
                    r.id.to_string()
                } else {
                    short_id(&r.id)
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

    if let Some(log_area) = log_area {
        let rows = if app.request_logs.is_empty() {
            vec![Line::from(if app.live {
                " No completed requests yet."
            } else {
                " Offline demo: no API requests."
            })]
        } else {
            app.request_logs
                .iter()
                .rev()
                .take(log_area.height.saturating_sub(2) as usize)
                .map(request_log_line)
                .collect()
        };
        frame.render_widget(Clear, log_area);
        frame.render_widget(
            Paragraph::new(rows).wrap(Wrap { trim: false }).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" HTTP requests · UTC · newest first "),
            ),
            log_area,
        );
    }

    let keys = if app.project_picker.is_some() {
        " ↑↓ Select project   Enter Confirm   Esc Cancel"
    } else if app.searching {
        " Enter Apply  Esc Clear"
    } else if area.width < 85 {
        " ↑↓ 1/2 / p Enter y   r Refresh l Logs q"
    } else {
        " ↑↓ Select   Enter Details   y Copy ID   p Project   r Refresh   l Logs   q Quit"
    };
    frame.render_widget(
        Paragraph::new(vec![
            if app.regions_error && app.notice.is_empty() {
                Line::from("Region names unavailable · r Retry · l Logs".yellow())
            } else {
                Line::from(app.notice.green())
            },
            Line::from(keys.gray()),
        ]),
        footer,
    );
    if let Some(index) = app.project_picker {
        let width = area.width.min(44);
        let height = (area.height - 2).min(
            u16::try_from(app.projects.len())
                .unwrap_or(u16::MAX)
                .saturating_add(3),
        );
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let rows = app.projects.iter().enumerate().map(|(i, project)| {
            let name = &project.name;
            if i == app.project {
                ListItem::new(format!("{name}  (current)"))
            } else {
                ListItem::new(name.as_str())
            }
        });
        let list = List::new(rows)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Switch project ")
                    .border_style(Style::default().fg(Color::Cyan)),
            )
            .highlight_symbol("› ")
            .highlight_style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            );
        frame.render_widget(Clear, popup);
        frame.render_stateful_widget(
            list,
            popup,
            &mut ListState::default().with_selected(Some(index)),
        );
    }
}

fn request_log_line(entry: &RequestLog) -> Line<'_> {
    let status_color = match entry.status {
        Some(200..=299) => Color::LightGreen,
        Some(400..=499) => Color::Rgb(255, 156, 73),
        Some(500..=599) | None => Color::LightRed,
        Some(_) => Color::Yellow,
    };
    let duration_color = if entry.elapsed_ms >= 750 {
        Color::Yellow
    } else {
        Color::LightGreen
    };
    let (path, query) = entry.uri.split_once('?').unwrap_or((&entry.uri, ""));
    let (prefix, endpoint) = path.rsplit_once('/').unwrap_or(("", path));
    let mut spans = vec![
        entry.time_utc.as_str().gray(),
        " · ".dark_gray(),
        "GET ".light_green().bold(),
        entry.outcome.as_str().fg(status_color).bold(),
        " · ".dark_gray(),
    ];
    if !prefix.is_empty() {
        spans.push(prefix.gray());
        spans.push("/".gray());
    }
    spans.push(endpoint.light_magenta());
    if !query.is_empty() {
        spans.push("?".dark_gray());
        spans.push(query.cyan());
    }
    spans.extend([
        " · ".dark_gray(),
        format!("{} ms", entry.elapsed_ms).fg(duration_color),
        " · request_id ".dark_gray(),
        entry.request_id.as_deref().unwrap_or("—").light_yellow(),
    ]);
    Line::from(spans)
}

fn short_id(id: &str) -> String {
    let chars: Vec<_> = id.chars().collect();
    if chars.len() <= 12 {
        return id.to_string();
    }
    format!(
        "{}…{}",
        chars[..8].iter().collect::<String>(),
        chars[chars.len() - 4..].iter().collect::<String>()
    )
}

fn status_color(status: &str) -> Color {
    match status {
        "ACTIVE" => Color::Green,
        "ERROR" => Color::Red,
        "BUILD" | "PROVISIONING" => Color::Yellow,
        _ => Color::Gray,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn lines(app: &App, elapsed: Duration, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app, elapsed)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    #[test]
    fn header_shows_project_id_and_updates_client_id_on_project_switch() {
        let mut app = App {
            live: true,
            ..App::default()
        };
        let first = lines(&app, Duration::ZERO, 120, 22);
        assert!(first[0].contains("CLOUD TUI (cid: 101) LIVE"));
        assert!(first[0].contains("Project: qa-sandbox(0) [p]"));
        app.project = 1;
        let second = lines(&app, Duration::ZERO, 70, 22);
        assert!(second[0].contains("CLOUD TUI (cid: 102) LIVE"));
        assert!(second[1].contains("Project: integration-lab(1) [p]"));
    }

    #[test]
    fn inventory_shows_region_name_and_creation_time_in_order() {
        for width in [68, 80, 100, 120] {
            let rows = lines(&App::default(), Duration::ZERO, width, 22);
            let header = rows.iter().find(|r| r.contains("REGION")).unwrap();
            let columns = ["REGION", "KEYSTONE NAME", "STATUS", "CREATED AT"];
            let offsets: Vec<_> = columns.iter().map(|c| header.find(c).unwrap()).collect();
            assert!(offsets.windows(2).all(|w| w[0] < w[1]));
            assert!(rows
                .iter()
                .any(|r| r.contains("FRA-TEST") && r.contains("2025-01-01 10:00:00Z")));
        }
    }

    #[test]
    fn log_line_orders_fields_and_colors_status_and_uri() {
        let mut entry = RequestLog {
            time_utc: "15:44:33".into(),
            uri: "https://example.org/cloud/v1/projects?limit=100".into(),
            status: Some(404),
            outcome: "HTTP 404".into(),
            elapsed_ms: 555,
            request_id: Some("sample-id".into()),
        };
        let line = request_log_line(&entry);
        let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            plain,
            "15:44:33 · GET HTTP 404 · https://example.org/cloud/v1/projects?limit=100 · 555 ms · request_id sample-id"
        );
        assert_eq!(line.spans[3].style.fg, Some(Color::Rgb(255, 156, 73)));
        assert_eq!(line.spans[7].style.fg, Some(Color::LightMagenta));
        assert_eq!(line.spans[9].style.fg, Some(Color::Cyan));
        assert_eq!(line.spans[11].style.fg, Some(Color::LightGreen));
        assert_eq!(
            line.spans.last().unwrap().style.fg,
            Some(Color::LightYellow)
        );
        entry.status = Some(200);
        entry.outcome = "HTTP 200".into();
        assert_eq!(
            request_log_line(&entry).spans[3].style.fg,
            Some(Color::LightGreen)
        );
        entry.status = Some(503);
        entry.outcome = "HTTP 503".into();
        entry.elapsed_ms = 781;
        entry.request_id = None;
        let line = request_log_line(&entry);
        assert_eq!(line.spans[3].style.fg, Some(Color::LightRed));
        assert_eq!(line.spans[11].style.fg, Some(Color::Yellow));
        assert_eq!(line.spans.last().unwrap().content, "—");
    }

    #[test]
    fn l_toggles_request_logs_above_footer() {
        let mut app = App::default();
        let rows = lines(&app, Duration::ZERO, 100, 20);
        assert!(rows[19].contains("r Refresh   l Logs"));
        assert!(!rows.iter().any(|r| r.contains("HTTP requests")));
        app.apply(KeyCode::Char('l'));
        let rows = lines(&app, Duration::ZERO, 100, 20);
        assert!(rows[3..17]
            .iter()
            .any(|r| r.contains("HTTP requests · UTC")));
        assert!(rows[17].contains("Filter:"));
        app.apply(KeyCode::Char('l'));
        assert!(!lines(&app, Duration::ZERO, 100, 20)
            .iter()
            .any(|r| r.contains("HTTP requests")));
    }

    #[test]
    fn api_dot_indicates_pending_success_and_error_separately_from_ui() {
        fn dots(app: &App) -> Vec<Color> {
            let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
            terminal
                .draw(|frame| draw(frame, app, Duration::ZERO))
                .unwrap();
            terminal.backend().buffer().content()[..100]
                .iter()
                .filter(|cell| cell.symbol() == "●")
                .map(|cell| cell.fg)
                .collect()
        }
        assert_eq!(dots(&App::default()), [Color::LightGreen, Color::DarkGray]);
        let mut app = App::live();
        app.project_loading = true;
        assert_eq!(dots(&app), [Color::LightGreen, Color::Yellow]);
        app.project_loading = false;
        app.loading = [true, true];
        assert_eq!(dots(&app), [Color::LightGreen, Color::Yellow]);
        app.errors[0] = Some("HTTP 500".into());
        app.loading[0] = false;
        assert_eq!(dots(&app), [Color::LightGreen, Color::Red]);
        app.errors[0] = None;
        app.loading = [false, false];
        assert_eq!(dots(&app), [Color::LightGreen, Color::LightGreen]);
    }

    #[test]
    fn demo_heartbeat_blinks_in_header() {
        let app = App::default();
        let lit = lines(&app, Duration::ZERO, 100, 20);
        let dim = lines(&app, Duration::from_millis(600), 100, 20);
        assert!(lit[0].contains("●"));
        assert!(lit[0].contains("G") && !lit[0].contains("UI ALIVE"));
        assert!(dim[0].contains("○"));
        assert!(lines(&app, Duration::from_millis(1200), 100, 20)[0].contains("●"));
    }

    #[test]
    fn active_filter_is_directly_above_keyboard_shortcuts_even_in_details() {
        let mut app = App::default();
        app.apply(KeyCode::Enter);
        app.apply(KeyCode::Char('/'));
        for c in "FRA".chars() {
            app.apply(KeyCode::Char(c));
        }
        for width in [60, 100] {
            let rows = lines(&app, Duration::ZERO, width, 20);
            assert!(rows[17].contains("Filter: FRA▏"));
            assert!(rows[19].contains("Enter Apply"));
            assert!(!rows[..17].iter().any(|row| row.contains("Filter:")));
        }
    }
}
