use crate::{
    api::Api,
    app::{App, DetailKey, DetailView, Kind, Project, Resource, ResourceDetails},
};
use std::{
    collections::{HashMap, HashSet},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

enum Update {
    Projects(Result<Vec<Project>, String>),
    Regions(Result<HashMap<u64, String>, String>),
    Detail(DetailKey, Result<Box<ResourceDetails>, String>),
    Resources {
        generation: u64,
        project_id: u64,
        kind: Kind,
        result: Result<Vec<Resource>, String>,
    },
}

pub struct Live {
    api: Api,
    tx: Sender<Update>,
    rx: Receiver<Update>,
    generation: u64,
    detail_gate: DetailGate,
}

impl Live {
    pub fn new(api: Api) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            api,
            tx,
            rx,
            generation: 0,
            detail_gate: DetailGate::default(),
        }
    }

    fn begin_batch(&mut self, app: &mut App) {
        self.api.begin_batch();
        app.api_unexpected_status = false;
    }

    fn load_regions(&mut self, app: &mut App) {
        if app.regions_loading {
            return;
        }
        app.regions_loading = true;
        app.regions_error = false;
        let tx = self.tx.clone();
        let api = self.api.clone();
        thread::spawn(move || {
            let _ = tx.send(Update::Regions(api.region_names()));
        });
    }

    pub fn load_projects(&mut self, app: &mut App) {
        if app.project_loading {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.begin_batch(app);
        self.load_regions(app);
        app.project_loading = true;
        app.project_error = None;
        app.project_picker = None;
        app.close_detail();
        app.resources.clear();
        app.loading = [false; 2];
        app.errors = [None, None];
        let tx = self.tx.clone();
        let api = self.api.clone();
        thread::spawn(move || {
            let _ = tx.send(Update::Projects(api.projects()));
        });
    }

    pub fn load_resources(&mut self, app: &mut App) {
        self.load_resources_inner(app, true);
    }

    fn load_resources_inner(&mut self, app: &mut App, new_batch: bool) {
        let Some(project_id) = app.current_project().map(|p| p.id) else {
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        app.resources.clear();
        app.index = 0;
        app.close_detail();
        if new_batch {
            self.begin_batch(app);
            if app.regions_error {
                self.load_regions(app);
            }
        }
        app.loading = [true; 2];
        app.errors = [None, None];
        for kind in [Kind::Vm, Kind::BareMetal] {
            let tx = self.tx.clone();
            let api = self.api.clone();
            let generation = self.generation;
            thread::spawn(move || {
                let result = api.resources(project_id, kind);
                let _ = tx.send(Update::Resources {
                    generation,
                    project_id,
                    kind,
                    result,
                });
            });
        }
    }

    pub fn load_detail(&mut self, app: &mut App) {
        let Some(key) = app.selected().map(DetailKey::from) else {
            return;
        };
        if !self.detail_gate.try_start(&key, Instant::now()) {
            return;
        }
        let previous = app.detail_view.take().filter(|view| view.key == key);
        if previous.is_none() {
            app.detail_scroll = 0;
        }
        app.detail = true;
        app.detail_requests_active = true;
        app.detail_view = Some(DetailView {
            key: key.clone(),
            payload: previous.and_then(|view| view.payload),
            loading: true,
            error: None,
        });
        let tx = self.tx.clone();
        let mut api = self.api.clone();
        api.begin_batch(); // Log through the same journal, but not the inventory status flag.
        thread::spawn(move || {
            let result = api.resource_details(&key).map(Box::new);
            let _ = tx.send(Update::Detail(key, result));
        });
    }

    pub fn poll(&mut self, app: &mut App) {
        if app.show_logs {
            app.request_logs = self.api.request_logs();
        }
        while let Ok(update) = self.rx.try_recv() {
            match update {
                Update::Detail(key, result) => {
                    self.detail_gate.finish(&key);
                    app.detail_requests_active = !self.detail_gate.in_flight.is_empty();
                    apply_detail(app, &key, result.map(|data| *data));
                }
                Update::Regions(result) => {
                    app.regions_loading = false;
                    match result {
                        Ok(names) => app.region_names = names,
                        Err(_) => app.regions_error = true,
                    }
                }
                Update::Projects(result) => {
                    app.project_loading = false;
                    match result {
                        Ok(projects) => {
                            let old = app.current_project().map(|p| p.id);
                            let index =
                                projects.iter().position(|p| Some(p.id) == old).unwrap_or(0);
                            app.projects = projects;
                            app.project = index;
                            app.close_detail();
                            if app.current_project().map(|p| p.id) != old {
                                app.query.clear();
                            }
                            self.load_resources_inner(app, false);
                        }
                        Err(error) => app.project_error = Some(format!("Projects: {error}")),
                    }
                }
                Update::Resources {
                    generation,
                    project_id,
                    kind,
                    result,
                } => {
                    accept_resources(app, self.generation, generation, project_id, kind, result);
                }
            }
        }
        app.api_unexpected_status = self.api.has_unexpected_status();
    }
}

#[derive(Default)]
struct DetailGate {
    last_started: Option<Instant>,
    in_flight: HashSet<DetailKey>,
}

impl DetailGate {
    fn try_start(&mut self, key: &DetailKey, now: Instant) -> bool {
        if self.in_flight.contains(key)
            || self
                .last_started
                .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return false;
        }
        self.last_started = Some(now);
        self.in_flight.insert(key.clone());
        true
    }

    fn finish(&mut self, key: &DetailKey) {
        self.in_flight.remove(key);
    }
}

fn apply_detail(app: &mut App, key: &DetailKey, result: Result<ResourceDetails, String>) {
    if !app.detail || !app.selected().is_some_and(|row| key.matches(row)) {
        return;
    }
    if let Some(view) = app.detail_view.as_mut().filter(|view| &view.key == key) {
        view.loading = false;
        match result {
            Ok(data) => {
                view.payload = Some(data);
                view.error = None;
            }
            Err(error) => view.error = Some(error),
        }
    }
}

fn accept_resources(
    app: &mut App,
    current_generation: u64,
    generation: u64,
    project_id: u64,
    kind: Kind,
    result: Result<Vec<Resource>, String>,
) {
    if generation != current_generation
        || !app.current_project().is_some_and(|p| p.id == project_id)
    {
        return;
    }
    let slot = kind.slot();
    app.loading[slot] = false;
    match result {
        Ok(resources) => {
            app.resources.retain(|r| r.kind != kind);
            app.resources.extend(resources);
        }
        Err(error) => app.errors[slot] = Some(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn response_for_an_unselected_resource_cannot_replace_the_current_card() {
        let mut app = App {
            live: true,
            detail: true,
            ..App::default()
        };
        let old = DetailKey::from(app.selected().unwrap());
        app.index = 1;
        let current = DetailKey::from(app.selected().unwrap());
        app.detail_view = Some(DetailView {
            key: current,
            payload: None,
            loading: true,
            error: None,
        });

        apply_detail(&mut app, &old, Err("stale response".into()));
        let current = app.active_detail().unwrap();
        assert!(current.loading && current.error.is_none());
    }

    #[test]
    fn detail_gate_discards_bursts_and_in_flight_duplicates() {
        let now = Instant::now();
        let a = DetailKey {
            kind: Kind::Vm,
            project_id: 1,
            id: "vm-a".into(),
        };
        let b = DetailKey {
            kind: Kind::BareMetal,
            project_id: 1,
            id: "bm-b".into(),
        };
        let mut gate = DetailGate::default();
        assert!(gate.try_start(&a, now));
        for ms in 1..1000 {
            assert!(!gate.try_start(&a, now + Duration::from_millis(ms)));
        }
        assert!(!gate.try_start(&b, now + Duration::from_millis(999)));
        assert!(!gate.try_start(&a, now + Duration::from_secs(1)));
        assert!(gate.try_start(&b, now + Duration::from_secs(1)));
        gate.finish(&a);
        assert!(!gate.try_start(&a, now + Duration::from_millis(1999)));
        assert!(gate.try_start(&a, now + Duration::from_secs(2)));
    }

    #[test]
    fn late_response_is_dropped_and_tab_errors_stay_independent() {
        let mut app = App::live();
        app.projects = vec![Project {
            id: 2,
            client_id: Some(101),
            name: "B".into(),
        }];
        app.loading = [true; 2];
        accept_resources(&mut app, 4, 3, 1, Kind::Vm, Err("stale error".into()));
        assert!(app.errors[0].is_none() && app.loading[0]);
        accept_resources(&mut app, 4, 4, 2, Kind::BareMetal, Err("HTTP 403".into()));
        accept_resources(
            &mut app,
            4,
            4,
            2,
            Kind::Vm,
            Ok(vec![Resource {
                kind: Kind::Vm,
                project_id: 2,
                name: "live-vm-b".into(),
                region: "2".into(),
                status: "ACTIVE".into(),
                created_at: "—".into(),
                id: "vm-b".into(),
                ip: "—".into(),
            }]),
        );
        assert_eq!(app.selected().unwrap().name, "live-vm-b");
        assert!(app.errors[0].is_none() && !app.loading[0]);
        assert_eq!(app.errors[1].as_deref(), Some("HTTP 403"));
    }
}
