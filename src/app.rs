use crate::{api::RequestLog, theme::Theme};
use crossterm::event::KeyCode;
use std::{borrow::Cow, collections::HashMap};

const PROJECTS: [&str; 2] = ["qa-sandbox", "integration-lab"];

pub struct Project {
    pub id: u64,
    pub client_id: Option<u64>,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Kind {
    #[default]
    Vm,
    BareMetal,
}

#[derive(Clone)]
pub struct Resource {
    pub kind: Kind,
    pub project_id: u64,
    pub name: Cow<'static, str>,
    pub region: Cow<'static, str>,
    pub status: Cow<'static, str>,
    pub created_at: Cow<'static, str>,
    pub id: Cow<'static, str>,
    pub ip: Cow<'static, str>,
    pub tags: Vec<(String, String)>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DetailKey {
    pub kind: Kind,
    pub project_id: u64,
    pub id: String,
}

impl DetailKey {
    pub fn matches(&self, row: &Resource) -> bool {
        self.kind == row.kind && self.project_id == row.project_id && self.id == row.id
    }
}

impl From<&Resource> for DetailKey {
    fn from(row: &Resource) -> Self {
        Self {
            kind: row.kind,
            project_id: row.project_id,
            id: row.id.to_string(),
        }
    }
}

pub struct ResourceDetails {
    pub name: String,
    pub status: String,
    pub region_id: Option<u64>,
    pub flavor: String,
    pub created_at: String,
    pub updated_at: String,
    pub image_id: String,
    pub image_name: String,
    pub volumes: Vec<VolumeDetail>,
    pub metadata_error: Option<String>,
    pub networks: Vec<NetworkDetail>,
    pub ports: usize,
}

#[derive(Default)]
pub struct NetworkDetail {
    pub network: Option<NamedId>,
    pub subnet_ids: Vec<String>,
    pub ips: Vec<String>,
    pub floating_ips: Vec<String>,
}

pub struct NamedId {
    pub id: String,
    pub name: Option<String>,
}

pub struct VolumeDetail {
    pub id: String,
    pub boot: bool,
    pub size_gib: Option<u64>,
    pub volume_type: String,
}

pub struct DetailView {
    pub key: DetailKey,
    pub payload: Option<ResourceDetails>,
    pub loading: bool,
    pub error: Option<String>,
}

macro_rules! demo {
    ($n:literal, $project:expr, $kind:ident, $name:literal, $region:literal, $status:literal, $ip:literal) => {
        Resource {
            kind: Kind::$kind,
            project_id: $project as u64,
            name: Cow::Borrowed($name),
            region: Cow::Borrowed($region),
            status: Cow::Borrowed($status),
            created_at: Cow::Borrowed("2025-01-01T10:00:00Z"),
            id: Cow::Borrowed(concat!("00000000-0000-4000-8000-0000000000", $n)),
            ip: Cow::Borrowed($ip),
            tags: Vec::new(),
        }
    };
}
static RESOURCES: [Resource; 9] = [
    demo!("01", 0, Vm, "demo-vm-01", "FRA", "ACTIVE", "192.0.2.11"),
    demo!("02", 0, Vm, "demo-vm-02", "LUX", "BUILD", "—"),
    demo!("03", 0, Vm, "demo-vm-03", "FRA", "ERROR", "—"),
    demo!("04", 0, Vm, "demo-vm-04", "WAW", "SHUTOFF", "192.0.2.14"),
    demo!(
        "05",
        0,
        BareMetal,
        "demo-bm-01",
        "FRA",
        "ACTIVE",
        "198.51.100.21"
    ),
    demo!("06", 0, BareMetal, "demo-bm-02", "LUX", "PROVISIONING", "—"),
    demo!("07", 1, Vm, "lab-vm-01", "FRA", "ACTIVE", "192.0.2.31"),
    demo!("08", 1, Vm, "lab-vm-02", "WAW", "BUILD", "—"),
    demo!(
        "09",
        1,
        BareMetal,
        "lab-bm-01",
        "WAW",
        "ACTIVE",
        "198.51.100.41"
    ),
];

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Quit,
    Copy(String),
    LoadResources,
    LoadDetail,
    ReloadProjects,
}

pub struct App {
    pub theme: Theme,
    pub api_origin: Option<String>,
    pub kind: Kind,
    pub live: bool,
    pub projects: Vec<Project>,
    pub resources: Vec<Resource>,
    pub project_loading: bool,
    pub region_names: HashMap<u64, String>,
    pub regions_loading: bool,
    pub regions_error: bool,
    pub api_unexpected_status: bool,
    pub project_error: Option<String>,
    pub loading: [bool; 2],
    pub errors: [Option<String>; 2],
    pub project: usize,
    pub project_picker: Option<usize>,
    pub index: usize,
    pub query: String,
    pub searching: bool,
    pub detail: bool,
    pub detail_view: Option<DetailView>,
    pub detail_scroll: u16,
    pub detail_requests_active: bool,
    pub auto_poll_active: bool,
    pub show_logs: bool,
    pub request_logs: Vec<RequestLog>,
    pub notice: &'static str,
}

impl Default for App {
    fn default() -> Self {
        let mut app = Self::live();
        app.live = false;
        app.projects = PROJECTS
            .iter()
            .enumerate()
            .map(|(id, name)| Project {
                id: id as u64,
                client_id: Some(101 + id as u64),
                name: (*name).into(),
            })
            .collect();
        app.resources = RESOURCES.to_vec();
        app
    }
}

impl Kind {
    pub fn slot(self) -> usize {
        usize::from(self == Self::BareMetal)
    }
}

impl App {
    pub fn live() -> Self {
        Self {
            live: true,
            theme: Theme::default(),
            api_origin: None,
            projects: vec![],
            resources: vec![],
            project_loading: false,
            region_names: HashMap::new(),
            regions_loading: false,
            regions_error: false,
            api_unexpected_status: false,
            project_error: None,
            loading: [false; 2],
            errors: [None, None],
            kind: Kind::Vm,
            project: 0,
            project_picker: None,
            index: 0,
            query: String::new(),
            searching: false,
            detail: false,
            detail_view: None,
            detail_scroll: 0,
            detail_requests_active: false,
            auto_poll_active: false,
            show_logs: false,
            request_logs: vec![],
            notice: "",
        }
    }

    pub fn current_project(&self) -> Option<&Project> {
        self.projects.get(self.project)
    }

    pub fn inventory_hint(&self) -> Option<(&str, bool)> {
        if self.project_loading {
            return Some(("Loading projects…", false));
        }
        if let Some(error) = &self.project_error {
            return Some((error, true));
        }
        if self.current_project().is_none() {
            return Some(("No projects available. Press r to retry.", false));
        }
        let slot = self.kind.slot();
        if self.loading[slot] {
            return Some(("Loading resources…", false));
        }
        if self.visible().is_empty() {
            self.errors[slot].as_deref().map(|error| (error, true))
        } else {
            None
        }
    }

    pub fn keystone_name(&self, resource: &Resource) -> &str {
        if !self.live {
            return match resource.region.as_ref() {
                "FRA" => "FRA-TEST",
                "LUX" => "LUX-TEST",
                "WAW" => "WAW-TEST",
                _ => "—",
            };
        }
        resource
            .region
            .parse::<u64>()
            .ok()
            .and_then(|id| self.region_names.get(&id))
            .map(String::as_str)
            .unwrap_or("—")
    }

    pub fn visible(&self) -> Vec<&Resource> {
        let query = self.query.to_ascii_lowercase();
        self.resources
            .iter()
            .filter(|r| {
                self.current_project().is_some_and(|p| r.project_id == p.id)
                    && r.kind == self.kind
                    && ([&r.name, &r.region, &r.status, &r.id, &r.ip, &r.created_at]
                        .iter()
                        .any(|s| s.to_ascii_lowercase().contains(&query))
                        || self.keystone_name(r).to_ascii_lowercase().contains(&query))
            })
            .collect()
    }

    pub fn selected(&self) -> Option<&Resource> {
        self.visible().get(self.index).copied()
    }

    pub fn close_detail(&mut self) {
        self.detail = false;
        self.detail_view = None;
        self.detail_scroll = 0;
    }

    pub fn active_detail(&self) -> Option<&DetailView> {
        let resource = self.selected()?;
        self.detail_view
            .as_ref()
            .filter(|view| self.detail && view.key.matches(resource))
    }

    fn select_kind(&mut self, kind: Kind) {
        self.kind = kind;
        self.index = 0;
        self.close_detail();
    }

    pub fn apply(&mut self, key: KeyCode) -> Action {
        self.notice = "";
        if let Some(index) = self.project_picker {
            match key {
                KeyCode::Esc | KeyCode::Char('p') => self.project_picker = None,
                KeyCode::Up | KeyCode::Char('k') => {
                    self.project_picker = Some(index.saturating_sub(1))
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.project_picker =
                        Some((index + 1).min(self.projects.len().saturating_sub(1)))
                }
                KeyCode::Enter => {
                    if self.project != index {
                        self.project = index;
                        self.index = 0;
                        self.query.clear();
                        self.close_detail();
                        self.project_picker = None;
                        return if self.live {
                            Action::LoadResources
                        } else {
                            Action::None
                        };
                    }
                    self.project_picker = None;
                }
                _ => {}
            }
            return Action::None;
        }
        if self.searching {
            match key {
                KeyCode::Esc => {
                    self.searching = false;
                    self.query.clear();
                    self.index = 0;
                }
                KeyCode::Enter => self.searching = false,
                KeyCode::Backspace => {
                    self.query.pop();
                    self.index = 0;
                }
                KeyCode::Char(c) => {
                    self.query.push(c);
                    self.index = 0;
                }
                _ => {}
            }
            return Action::None;
        }
        match key {
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('l') => self.show_logs = !self.show_logs,
            KeyCode::Char('t') => self.theme = self.theme.next(),
            KeyCode::Char('/') => {
                self.close_detail();
                self.searching = true;
            }
            KeyCode::Char('1') => self.select_kind(Kind::Vm),
            KeyCode::Char('2') => self.select_kind(Kind::BareMetal),
            KeyCode::Tab => self.select_kind(if self.kind == Kind::Vm {
                Kind::BareMetal
            } else {
                Kind::Vm
            }),
            KeyCode::Char('p') if !self.projects.is_empty() && !self.project_loading => {
                self.project_picker = Some(self.project)
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let next = self.index.saturating_sub(1);
                if self.index != next {
                    self.close_detail();
                    self.index = next;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let next = (self.index + 1).min(self.visible().len().saturating_sub(1));
                if self.index != next {
                    self.close_detail();
                    self.index = next;
                }
            }
            KeyCode::PageUp => self.detail_scroll = self.detail_scroll.saturating_sub(4),
            KeyCode::PageDown if self.detail => {
                self.detail_scroll = self.detail_scroll.saturating_add(4).min(32)
            }
            KeyCode::PageDown if self.selected().is_some_and(|row| !row.tags.is_empty()) => {
                self.detail_scroll = self.detail_scroll.saturating_add(4)
            }
            KeyCode::Enter if self.selected().is_some() && self.live => return Action::LoadDetail,
            KeyCode::Enter if self.selected().is_some() => self.detail = !self.detail,
            KeyCode::Esc if self.detail => self.close_detail(),
            KeyCode::Esc => {
                self.detail_scroll = 0;
                self.query.clear();
                self.index = 0;
            }
            KeyCode::Char('y') => {
                if let Some(r) = self.selected() {
                    return Action::Copy(r.id.to_string());
                }
            }
            KeyCode::Char('P') if self.live => return Action::ReloadProjects,
            KeyCode::Char('r')
                if self.live && (self.project_loading || self.loading.iter().any(|&busy| busy)) => {
            }
            KeyCode::Char('r') if self.live => {
                return if self.current_project().is_some() && self.project_error.is_none() {
                    Action::LoadResources
                } else {
                    Action::ReloadProjects
                }
            }
            KeyCode::Char('r') => self.notice = "Demo refreshed (no API calls)",
            _ => {}
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_with_vm_across_regions() {
        let app = App::default();
        assert_eq!(
            app.visible()
                .iter()
                .map(|x| x.region.as_ref())
                .collect::<Vec<_>>(),
            ["FRA", "LUX", "FRA", "WAW"]
        );
    }

    #[test]
    fn filtering_matches_case_insensitively_and_empty_results_have_no_selection() {
        let mut app = App::default();
        app.apply(KeyCode::Down);
        app.apply(KeyCode::Char('/'));
        for c in "wAw".chars() {
            app.apply(KeyCode::Char(c));
        }
        assert_eq!(app.selected().unwrap().region, "WAW");
        app.apply(KeyCode::Char('x'));
        assert!(app.selected().is_none());
        app.apply(KeyCode::Esc);
        assert_eq!(app.selected().unwrap().name, "demo-vm-01");
    }

    #[test]
    fn tabs_and_project_changes_reset_the_selection() {
        let mut app = App::default();
        app.apply(KeyCode::Down);
        app.apply(KeyCode::Char('2'));
        assert_eq!(app.selected().unwrap().name, "demo-bm-01");
        app.apply(KeyCode::Char('p'));
        app.apply(KeyCode::Down);
        app.apply(KeyCode::Enter);
        assert_eq!(app.selected().unwrap().project_id, 1);
        app.apply(KeyCode::Char('1'));
        assert_eq!(app.selected().unwrap().name, "lab-vm-01");
    }

    #[test]
    fn detail_mode_and_quit_are_separate() {
        let mut app = App::default();
        assert_eq!(app.apply(KeyCode::Enter), Action::None);
        assert!(app.detail);
        app.apply(KeyCode::Esc);
        assert!(!app.detail);
        assert_eq!(app.apply(KeyCode::Char('q')), Action::Quit);
    }

    #[test]
    fn selection_is_bounded_and_copy_uses_the_selected_full_id() {
        let mut app = App::default();
        app.apply(KeyCode::Up);
        assert_eq!(app.index, 0);
        for _ in 0..9 {
            app.apply(KeyCode::Down);
        }
        assert_eq!(app.index, 3);
        assert_eq!(
            app.apply(KeyCode::Char('y')),
            Action::Copy("00000000-0000-4000-8000-000000000004".into())
        );
    }
    #[test]
    fn project_picker_can_cancel_without_changing_the_project_or_filter() {
        let mut app = App {
            query: "FRA".to_string(),
            ..App::default()
        };
        app.apply(KeyCode::Char('p'));
        app.apply(KeyCode::Down);
        assert_eq!(app.project, 0);
        assert_eq!(app.project_picker, Some(1));
        app.apply(KeyCode::Esc);
        assert_eq!(app.project_picker, None);
        assert_eq!(app.project, 0);
        assert_eq!(app.query, "FRA");
    }

    #[test]
    fn project_picker_confirms_selection_and_clears_stale_resource_filter() {
        let mut app = App::default();
        app.apply(KeyCode::Char('2'));
        app.query = "demo-bm".to_string();
        app.apply(KeyCode::Char('p'));
        app.apply(KeyCode::Down);
        app.apply(KeyCode::Down);
        app.apply(KeyCode::Enter);
        assert_eq!(app.selected().unwrap().name, "lab-bm-01");
        assert_eq!(app.project_picker, None);
        assert!(app.query.is_empty());
        app.apply(KeyCode::Char('p'));
        assert_eq!(app.project_picker, Some(1));
    }
}
