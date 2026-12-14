use crate::{
    api::Api,
    app::{App, Kind, Project, Resource},
};
use std::{
    collections::HashMap,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

enum Update {
    Projects(Result<Vec<Project>, String>),
    Regions(Result<HashMap<u64, String>, String>),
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
}

impl Live {
    pub fn new(api: Api) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            api,
            tx,
            rx,
            generation: 0,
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
        app.detail = false;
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

    pub fn poll(&mut self, app: &mut App) {
        if app.show_logs {
            app.request_logs = self.api.request_logs();
        }
        while let Ok(update) = self.rx.try_recv() {
            match update {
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
                            app.detail = false;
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
