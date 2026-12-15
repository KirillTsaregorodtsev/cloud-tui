use crate::{
    api::{Api, InventoryPage, RequestError},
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
    Detail(DetailKey, Result<Box<ResourceDetails>, RequestError>),
    AutoInventory(u64, Result<InventoryPage, String>),
    AutoDetail(u64, DetailKey, Result<Box<ResourceDetails>, RequestError>),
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
    auto: AutoPoll,
}

impl Live {
    pub fn new(api: Api, interval: Option<Duration>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            api,
            tx,
            rx,
            generation: 0,
            detail_gate: DetailGate::default(),
            auto: AutoPoll::new(interval, Instant::now()),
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

    fn sync_auto_scope(&mut self, app: &App) {
        self.auto
            .set_scope(app.current_project().map(|project| Scope {
                generation: self.generation,
                project_id: project.id,
                kind: app.kind,
            }));
    }

    fn start_auto(&mut self, app: &App, now: Instant) {
        let Some(scope) = self.auto.scope else { return };
        if app.project_loading
            || app.project_error.is_some()
            || app.loading.iter().any(|&busy| busy)
            || !self.auto.due(now)
        {
            return;
        }
        self.auto.last_start = now;
        let epoch = self.auto.epoch;
        self.auto.pending_epoch = Some(epoch);
        let mut api = self.api.clone();
        api.begin_batch(); // Auto failures apply only if the scope is still current.
        let tx = self.tx.clone();
        let detail = app
            .active_detail()
            .filter(|view| !view.loading)
            .map(|view| view.key.clone());
        if self.auto.prefer_detail {
            if let Some(key) = detail.filter(|key| self.detail_gate.try_start(key, now)) {
                self.auto.prefer_detail = false;
                thread::spawn(move || {
                    let result = api.resource_details_core(&key).map(Box::new);
                    let _ = tx.send(Update::AutoDetail(epoch, key, result));
                });
                return;
            }
        }
        self.auto.prefer_detail = true;
        let offset = self.auto.offset;
        thread::spawn(move || {
            let result = api.inventory_page(scope.project_id, scope.kind, offset);
            let _ = tx.send(Update::AutoInventory(epoch, result));
        });
    }

    fn accept_auto_page(
        &mut self,
        app: &mut App,
        epoch: u64,
        result: Result<InventoryPage, String>,
    ) {
        self.auto.pending_epoch = None;
        if epoch != self.auto.epoch {
            return;
        }
        let Some(scope) = self.auto.scope else { return };
        let Some(result) = self.auto.add_page(result) else {
            return;
        };
        accept_resources(
            app,
            self.generation,
            scope.generation,
            scope.project_id,
            scope.kind,
            result,
        );
    }

    pub fn poll(&mut self, app: &mut App) {
        self.sync_auto_scope(app);
        if app.show_logs {
            app.request_logs = self.api.request_logs();
        }
        while let Ok(update) = self.rx.try_recv() {
            match update {
                Update::Detail(key, result) => {
                    self.detail_gate.finish(&key);
                    if apply_detail_response(app, &key, result.map(|data| *data), false) {
                        self.auto.invalidate();
                    }
                }
                Update::AutoInventory(epoch, result) => {
                    self.sync_auto_scope(app);
                    self.accept_auto_page(app, epoch, result);
                }
                Update::AutoDetail(epoch, key, result) => {
                    self.auto.pending_epoch = None;
                    self.detail_gate.finish(&key);
                    self.sync_auto_scope(app);
                    if epoch == self.auto.epoch
                        && apply_detail_response(app, &key, result.map(|data| *data), true)
                    {
                        self.auto.invalidate();
                    }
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
        self.sync_auto_scope(app);
        self.start_auto(app, Instant::now());
        app.auto_poll_active = self.auto.pending_epoch == Some(self.auto.epoch);
        app.detail_requests_active = !self.detail_gate.in_flight.is_empty();
        app.api_unexpected_status = self.api.has_unexpected_status();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    generation: u64,
    project_id: u64,
    kind: Kind,
}

struct AutoPoll {
    interval: Option<Duration>,
    last_start: Instant,
    scope: Option<Scope>,
    epoch: u64,
    pending_epoch: Option<u64>,
    prefer_detail: bool,
    offset: usize,
    pages: usize,
    snapshot: Vec<Resource>,
    ids: HashSet<String>,
}

impl AutoPoll {
    fn new(interval: Option<Duration>, now: Instant) -> Self {
        Self {
            interval,
            last_start: now,
            scope: None,
            epoch: 0,
            pending_epoch: None,
            prefer_detail: false,
            offset: 0,
            pages: 0,
            snapshot: vec![],
            ids: HashSet::new(),
        }
    }

    fn due(&self, now: Instant) -> bool {
        self.pending_epoch.is_none()
            && self
                .interval
                .is_some_and(|interval| now.duration_since(self.last_start) >= interval)
    }

    fn set_scope(&mut self, scope: Option<Scope>) {
        if self.scope != scope {
            self.scope = scope;
            self.invalidate();
        }
    }

    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.prefer_detail = false;
        self.clear_pages();
    }

    fn clear_pages(&mut self) {
        self.offset = 0;
        self.pages = 0;
        self.snapshot.clear();
        self.ids.clear();
    }

    fn add_page(
        &mut self,
        result: Result<InventoryPage, String>,
    ) -> Option<Result<Vec<Resource>, String>> {
        let page = match result {
            Ok(page) => page,
            Err(error) => {
                self.clear_pages();
                return Some(Err(error));
            }
        };
        self.offset += page.rows.len();
        self.pages += 1;
        let len = self.snapshot.len();
        self.snapshot.extend(
            page.rows
                .into_iter()
                .filter(|row| self.ids.insert(row.id.to_string())),
        );
        if page.complete {
            let resources = std::mem::take(&mut self.snapshot);
            self.clear_pages();
            return Some(Ok(resources));
        }
        if self.snapshot.len() == len || self.pages >= 100 {
            self.clear_pages();
            return Some(Err("Could not complete inventory pagination".into()));
        }
        None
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

/// Return true if the resource vanished and pending inventory pages should be discarded.
fn apply_detail_response(
    app: &mut App,
    key: &DetailKey,
    result: Result<ResourceDetails, RequestError>,
    auto: bool,
) -> bool {
    let Some(view) = app.active_detail().filter(|view| &view.key == key) else {
        return false;
    };
    match result {
        Err(error) if error.status == Some(404) => {
            app.resources.retain(|row| !key.matches(row));
            app.close_detail();
            app.index = app.index.min(app.visible().len().saturating_sub(1));
            true
        }
        Err(error) => {
            apply_detail(app, key, Err(error.message));
            false
        }
        Ok(mut details) => {
            if auto {
                if let Some(previous) = &view.payload {
                    reuse_metadata(&mut details, previous);
                }
            }
            apply_detail(app, key, Ok(details));
            false
        }
    }
}

fn reuse_metadata(fresh: &mut ResourceDetails, previous: &ResourceDetails) {
    if fresh.region_id != previous.region_id {
        return;
    }
    let boot = |details: &ResourceDetails| {
        details
            .volumes
            .iter()
            .find(|volume| volume.boot)
            .map(|volume| volume.id.clone())
    };
    if fresh.image_id == "—" && boot(fresh).is_some_and(|id| Some(id) == boot(previous)) {
        fresh.image_id.clone_from(&previous.image_id);
    }
    if fresh.image_id != "—" && fresh.image_id == previous.image_id && fresh.image_name == "—" {
        fresh.image_name.clone_from(&previous.image_name);
    }
    for volume in &mut fresh.volumes {
        if let Some(old) = previous.volumes.iter().find(|old| old.id == volume.id) {
            volume.size_gib = old.size_gib;
            volume.volume_type.clone_from(&old.volume_type);
        }
    }
    for network in &mut fresh.networks {
        if let Some(reference) = &mut network.network {
            if reference.name.is_none() {
                reference.name = previous
                    .networks
                    .iter()
                    .filter_map(|n| n.network.as_ref())
                    .find(|old| old.id == reference.id)
                    .and_then(|old| old.name.clone());
            }
        }
        for reference in &mut network.subnets {
            if reference.name.is_none() {
                reference.name = previous
                    .networks
                    .iter()
                    .flat_map(|n| &n.subnets)
                    .find(|old| old.id == reference.id)
                    .and_then(|old| old.name.clone());
            }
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
            app.errors[slot] = None;
            let previous = (kind == app.kind)
                .then(|| app.selected().map(DetailKey::from))
                .flatten();
            app.resources
                .retain(|r| r.kind != kind || r.project_id != project_id);
            app.resources.extend(resources);
            if kind == app.kind {
                let visible = app.visible();
                let retained = previous
                    .as_ref()
                    .and_then(|key| visible.iter().position(|row| key.matches(row)));
                app.index =
                    retained.unwrap_or_else(|| app.index.min(visible.len().saturating_sub(1)));
                if previous.is_some() && retained.is_none() {
                    app.close_detail();
                }
            }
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
    fn refreshed_inventory_keeps_selection_when_a_row_is_inserted_above_it() {
        let mut app = App {
            live: true,
            detail: true,
            detail_scroll: 8,
            ..App::default()
        };
        let selected = app.selected().unwrap().clone();
        let mut another = selected.clone();
        another.id = "new-vm".into();
        accept_resources(
            &mut app,
            1,
            1,
            selected.project_id,
            Kind::Vm,
            Ok(vec![another, selected.clone()]),
        );
        assert_eq!(app.selected().unwrap().id, selected.id);
        assert!(app.detail);
        assert_eq!(app.detail_scroll, 8);
        accept_resources(&mut app, 1, 1, selected.project_id, Kind::Vm, Ok(vec![]));
        assert!(!app.detail);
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
    fn auto_poll_alternates_single_requests_and_returns_to_list_on_delete() {
        let (url, server) = crate::api::tests::mock(vec![
            (
                "/cloud/v1/projects/0/instances?limit=100&offset=0",
                200,
                r#"{"count":2,"results":[{"id":"00000000-0000-4000-8000-000000000001","name":"Vanishing VM"},{"id":"kept-vm","name":"Other VM"}]}"#,
            ),
            (
                "/cloud/v1/projects/0/instances/00000000-0000-4000-8000-000000000001",
                404,
                r#"{"request_id":"removed"}"#,
            ),
            (
                "/cloud/v1/projects/0/baremetal/servers?limit=100&offset=0",
                200,
                r#"{"count":1,"results":[{"id":"bm-1","name":"Bare Metal"}]}"#,
            ),
        ]);
        let api = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        let mut app = App {
            live: true,
            detail: true,
            ..App::default()
        };
        let key = DetailKey::from(app.selected().unwrap());
        app.detail_view = Some(DetailView {
            key,
            payload: None,
            loading: false,
            error: None,
        });
        let mut live = Live::new(api, Some(Duration::from_secs(5)));
        let start = live.auto.last_start;
        live.sync_auto_scope(&app);
        let tick = |secs| start + Duration::from_secs(secs);
        live.start_auto(&app, tick(4));
        assert!(live.auto.pending_epoch.is_none());
        live.start_auto(&app, tick(5));
        live.start_auto(&app, tick(11)); // An unprocessed result cannot overlap.
        let result = live.rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(result, Update::AutoInventory(_, _)));
        live.tx.send(result).unwrap();
        live.poll(&mut app);
        assert_eq!(app.selected().unwrap().name, "Vanishing VM");
        assert!(app.detail);

        live.start_auto(&app, tick(9));
        assert!(live.auto.pending_epoch.is_none());
        live.start_auto(&app, tick(10));
        let result = live.rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(result, Update::AutoDetail(_, _, _)));
        live.tx.send(result).unwrap();
        live.poll(&mut app);
        assert!(!app.detail);
        assert_eq!(app.selected().unwrap().id, "kept-vm");

        app.apply(crossterm::event::KeyCode::Char('2'));
        live.sync_auto_scope(&app);
        live.start_auto(&app, tick(15));
        let result = live.rx.recv_timeout(Duration::from_secs(2)).unwrap();
        live.tx.send(result).unwrap();
        live.poll(&mut app);
        assert_eq!(app.selected().unwrap().id, "bm-1");
        assert_eq!(live.api.request_logs().len(), 3);
        server.join().unwrap();
    }

    #[test]
    fn auto_poll_discards_pending_pages_on_tab_change_and_keeps_last_good_list_on_error() {
        let api = Api::new("https://example.org/cloud", "synthetic-test-key").unwrap();
        let mut live = Live::new(api, None);
        let mut app = App {
            live: true,
            ..App::default()
        };
        let vm = app.selected().unwrap().clone();
        live.sync_auto_scope(&app);
        let vm_epoch = live.auto.epoch;
        live.accept_auto_page(
            &mut app,
            vm_epoch,
            Ok(InventoryPage {
                complete: false,
                rows: vec![vm.clone()],
            }),
        );
        assert_eq!(live.auto.offset, 1);
        app.apply(crossterm::event::KeyCode::Char('2'));
        live.sync_auto_scope(&app);
        assert_eq!(live.auto.offset, 0);
        let metal = app.selected().unwrap().clone();
        live.accept_auto_page(&mut app, vm_epoch, Err("stale error".into()));
        assert_eq!(app.selected().unwrap().id, metal.id);
        assert!(app.errors.iter().all(Option::is_none));
        live.accept_auto_page(&mut app, live.auto.epoch, Err("HTTP 503".into()));
        assert_eq!(app.selected().unwrap().id, metal.id);
        assert!(app.inventory_hint().is_none());
        assert_eq!(
            app.errors[Kind::BareMetal.slot()].as_deref(),
            Some("HTTP 503")
        );
        assert!(!live.auto.due(Instant::now() + Duration::from_secs(3600)));
    }

    #[test]
    fn automatic_core_details_reuses_only_metadata_for_matching_ids() {
        let (url, server) = crate::api::tests::mock(vec![
            (
                "/cloud/v1/projects/1/instances/vm-1",
                200,
                r#"{"id":"vm-1","region_id":12,"status":"active","boot_volume_id":"boot-1","data_volume_ids":["data-1"],"interfaces":[{"network_id":"net-1"}]}"#,
            ),
            (
                "/cloud/v1/volumes/1/12?instance_id=vm-1&limit=1000&offset=0",
                200,
                r#"{"results":[{"id":"boot-1","size":16,"volume_type":"standard","volume_image_metadata":{"image_id":"image-1","image_name":"Example Linux"}},{"id":"data-1","size":128,"volume_type":"standard"}]}"#,
            ),
            (
                "/cloud/v1/networks/1/12/net-1",
                200,
                r#"{"id":"net-1","name":"Private"}"#,
            ),
            (
                "/cloud/v1/projects/1/instances/vm-1",
                200,
                r#"{"id":"vm-1","region_id":12,"status":"stopped","boot_volume_id":"boot-1","data_volume_ids":["data-2"],"interfaces":[{"network_id":"net-1"},{"network_id":"net-2"}]}"#,
            ),
        ]);
        let api = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        let key = DetailKey {
            id: "vm-1".into(),
            project_id: 1,
            kind: Kind::Vm,
        };
        let previous = api.resource_details(&key).unwrap();
        let mut fresh = api.resource_details_core(&key).unwrap();
        reuse_metadata(&mut fresh, &previous);
        assert_eq!(fresh.status, "STOPPED");
        assert_eq!(fresh.image_name, "Example Linux");
        assert_eq!(fresh.volumes[0].size_gib, Some(16));
        assert_eq!(fresh.volumes[1].id, "data-2");
        assert!(fresh.volumes[1].size_gib.is_none());
        assert_eq!(
            fresh.networks[0].network.as_ref().unwrap().name.as_deref(),
            Some("Private")
        );
        assert!(fresh.networks[1].network.as_ref().unwrap().name.is_none());
        server.join().unwrap();
        assert_eq!(api.request_logs().len(), 4);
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
