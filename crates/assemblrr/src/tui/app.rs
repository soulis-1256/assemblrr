use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;

use assemblrr_protocol::{
    ApplySetupResponse, CancelRequestResponse, DaemonInfoResponse, DownloadItem, DownloadsResponse,
    HealthResponse, IndexerEntry, IndexersResponse, PendingRequestsResponse, RetrySearchResponse,
    ServiceLogsResponse, SetupRecovery, SetupSchemaResponse, SetupStatus, StackActionResponse,
    StackStatusResponse, SubtitleProviderEntry, SubtitleProvidersResponse, TransferLimits,
    UpdateIndexersResponse, UpdateSubtitleProvidersResponse, VerifyStepResponse, WsEvent,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use crate::cli;
use crate::tui::api::{DaemonClient, WsConnectionEvent};
use crate::tui::form::{PickerKind, SchemaForm, TextInput};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Stack,
    Settings,
    Sources,
    Activity,
    Daemon,
}

impl Tab {
    pub const ALL: [Tab; 5] = [
        Tab::Stack,
        Tab::Settings,
        Tab::Sources,
        Tab::Activity,
        Tab::Daemon,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Stack => "Stack",
            Tab::Settings => "Settings",
            Tab::Sources => "Sources",
            Tab::Activity => "Activity",
            Tab::Daemon => "Daemon",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Tab::Stack => "Stk",
            Tab::Settings => "Cfg",
            Tab::Sources => "Src",
            Tab::Activity => "Act",
            Tab::Daemon => "Dmn",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone)]
pub enum Mode {
    SetupWizard,
    ApplyProgress(ApplyProgressState),
    Dashboard,
}

#[derive(Debug, Clone)]
pub struct ApplyProgressState {
    pub phase: String,
    pub message: String,
    pub progress_percent: u8,
    pub services: BTreeMap<String, (String, Option<String>)>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
    pub done: bool,
}

impl Default for ApplyProgressState {
    fn default() -> Self {
        Self {
            phase: "starting".to_string(),
            message: "Saving configuration…".to_string(),
            progress_percent: 5,
            services: BTreeMap::new(),
            warnings: Vec::new(),
            error: None,
            done: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogsViewState {
    pub service_id: String,
    pub service_name: String,
    pub tail: u32,
    pub lines: Vec<String>,
    pub scroll: u16,
    pub follow_bottom: bool,
    /// Updated during draw based on wrapped visual lines so scrolling never clips.
    pub last_max_scroll: Cell<u16>,
    pub loading: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourcesKind {
    Indexers,
    SubtitleProviders,
}

#[derive(Debug, Clone)]
pub struct SourcesState {
    pub kind: SourcesKind,
    pub searching: bool,
    pub indexers_query: TextInput,
    pub providers_query: TextInput,
    pub indexers_cursor: usize,
    pub providers_cursor: usize,
    pub prowlarr_ready: bool,
    pub bazarr_ready: bool,
    pub indexers: Vec<IndexerEntry>,
    pub providers: Vec<SubtitleProviderEntry>,
    pub selected_indexers: Vec<String>,
    pub selected_providers: Vec<String>,
    pub dirty_indexers: bool,
    pub dirty_providers: bool,
    pub loaded_indexers: bool,
    pub loaded_providers: bool,
}

impl Default for SourcesState {
    fn default() -> Self {
        Self {
            kind: SourcesKind::Indexers,
            searching: false,
            indexers_query: TextInput::default(),
            providers_query: TextInput::default(),
            indexers_cursor: 0,
            providers_cursor: 0,
            prowlarr_ready: false,
            bazarr_ready: false,
            indexers: Vec::new(),
            providers: Vec::new(),
            selected_indexers: Vec::new(),
            selected_providers: Vec::new(),
            dirty_indexers: false,
            dirty_providers: false,
            loaded_indexers: false,
            loaded_providers: false,
        }
    }
}

impl SourcesState {
    pub fn active_ready(&self) -> bool {
        match self.kind {
            SourcesKind::Indexers => self.prowlarr_ready,
            SourcesKind::SubtitleProviders => self.bazarr_ready,
        }
    }

    pub fn active_loaded(&self) -> bool {
        match self.kind {
            SourcesKind::Indexers => self.loaded_indexers,
            SourcesKind::SubtitleProviders => self.loaded_providers,
        }
    }

    pub fn active_dirty(&self) -> bool {
        match self.kind {
            SourcesKind::Indexers => self.dirty_indexers,
            SourcesKind::SubtitleProviders => self.dirty_providers,
        }
    }

    pub fn has_any_dirty(&self) -> bool {
        self.dirty_indexers || self.dirty_providers
    }

    pub fn active_query(&self) -> &TextInput {
        match self.kind {
            SourcesKind::Indexers => &self.indexers_query,
            SourcesKind::SubtitleProviders => &self.providers_query,
        }
    }

    pub fn active_query_mut(&mut self) -> &mut TextInput {
        match self.kind {
            SourcesKind::Indexers => &mut self.indexers_query,
            SourcesKind::SubtitleProviders => &mut self.providers_query,
        }
    }

    pub fn active_cursor_mut(&mut self) -> &mut usize {
        match self.kind {
            SourcesKind::Indexers => &mut self.indexers_cursor,
            SourcesKind::SubtitleProviders => &mut self.providers_cursor,
        }
    }

    pub fn active_len(&self) -> usize {
        match self.kind {
            SourcesKind::Indexers => self.indexers.len(),
            SourcesKind::SubtitleProviders => self.providers.len(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityPane {
    Downloads,
    Requests,
}

#[derive(Debug, Clone)]
pub struct LimitsModalState {
    pub focus: usize,
    pub dl_kib: TextInput,
    pub ul_kib: TextInput,
}

#[derive(Debug, Clone)]
pub struct ActivityState {
    pub pane: ActivityPane,
    pub downloads: Vec<DownloadItem>,
    pub requests: PendingRequestsResponse,
    pub limits: TransferLimits,
    pub limits_available: bool,
    pub downloads_error: Option<String>,
    pub requests_error: Option<String>,
    pub dl_cursor: usize,
    pub req_cursor: usize,
    pub limits_modal: Option<LimitsModalState>,
    pub loaded: bool,
}

impl Default for ActivityState {
    fn default() -> Self {
        Self {
            pane: ActivityPane::Downloads,
            downloads: Vec::new(),
            requests: PendingRequestsResponse::default(),
            limits: TransferLimits::default(),
            limits_available: false,
            downloads_error: None,
            requests_error: None,
            dl_cursor: 0,
            req_cursor: 0,
            limits_modal: None,
            loaded: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub message: String,
    pub level: ToastLevel,
    pub expires_at_tick: u64,
}

#[derive(Debug, Clone)]
pub enum ConfirmKind {
    StopStack,
    CancelRequest { id: String },
    DiscardSettings,
    LeaveWizard,
    QuitWithUnsaved,
}

#[derive(Debug, Clone)]
pub struct ConfirmAction {
    pub title: String,
    pub prompt: String,
    pub kind: ConfirmKind,
}

#[derive(Debug)]
pub enum AppMsg {
    HealthLoaded(Result<HealthResponse, String>),
    DaemonInfoLoaded(Result<DaemonInfoResponse, String>),
    SetupStatusLoaded(Result<SetupStatus, String>),
    BrowserOpened(Result<(), String>),
    SchemaLoaded {
        generation: u64,
        for_wizard: bool,
        replace_id: Option<String>,
        result: Result<SetupSchemaResponse, String>,
    },
    StepVerified {
        generation: u64,
        result: Result<VerifyStepResponse, String>,
    },
    SetupApplyStarted(Result<ApplySetupResponse, String>),
    StackStatusLoaded(Result<StackStatusResponse, String>),
    StackActionDone {
        action: String,
        result: Result<StackActionResponse, String>,
    },
    LogsLoaded {
        service_id: String,
        result: Result<ServiceLogsResponse, String>,
    },
    IndexersLoaded {
        sync_selected: bool,
        result: Result<IndexersResponse, String>,
    },
    IndexersSaved(Result<UpdateIndexersResponse, String>),
    ProvidersLoaded {
        sync_selected: bool,
        result: Result<SubtitleProvidersResponse, String>,
    },
    ProvidersSaved(Result<UpdateSubtitleProvidersResponse, String>),
    DownloadsLoaded(Result<DownloadsResponse, String>),
    RequestsLoaded(Result<PendingRequestsResponse, String>),
    LimitsLoaded(Result<TransferLimits, String>),
    LimitsSaved(Result<TransferLimits, String>),
    RequestRetried(Result<RetrySearchResponse, String>),
    RequestCancelled(Result<CancelRequestResponse, String>),
    DaemonServiceChanged {
        installed: bool,
        result: Result<(), String>,
    },
    Ws(WsConnectionEvent),
}

pub struct App {
    pub port: u16,
    pub config_path: PathBuf,
    pub should_quit: bool,
    pub tick: u64,
    pub ws_connected: bool,
    pub health: Option<HealthResponse>,
    pub daemon_info: Option<DaemonInfoResponse>,
    pub daemon_info_unsupported: bool,
    pub daemon_clients_selected: usize,
    pub show_ssh_modal: bool,
    pub ssh_modal_scroll: u16,
    pub ssh_modal_max_scroll: Cell<u16>,
    pub pending_clipboard: Option<String>,
    pub mode: Mode,
    pub tab: Tab,
    pub busy_label: Option<String>,
    busy_since_tick: u64,
    busy_immediate: bool,
    pub stack_busy: bool,
    pub toast: Option<Toast>,
    pub show_help: bool,
    pub confirm_modal: Option<ConfirmAction>,
    pub setup_recovery: Option<SetupRecovery>,
    pub show_recovery_modal: bool,
    pub setup_warnings: Vec<String>,
    wizard_generation: u64,
    verifying: bool,
    applying: bool,
    pub wizard_form: Option<SchemaForm>,
    pub settings_form: Option<SchemaForm>,
    pub settings_focus_sidebar: bool,
    pub stack_status: Option<StackStatusResponse>,
    pub stack_selected: usize,
    pub logs_view: Option<LogsViewState>,
    pub sources: SourcesState,
    pub activity: ActivityState,
    pub daemon_service_installed: bool,
    client: Option<DaemonClient>,
    tx: Option<mpsc::UnboundedSender<AppMsg>>,
}

impl App {
    pub fn new(
        port: u16,
        config_path: PathBuf,
        initial_health: HealthResponse,
        start_in_setup: bool,
        client: Option<DaemonClient>,
        tx: Option<mpsc::UnboundedSender<AppMsg>>,
    ) -> Self {
        let mode = if start_in_setup || !initial_health.installed {
            Mode::SetupWizard
        } else {
            Mode::Dashboard
        };
        Self {
            port,
            config_path,
            should_quit: false,
            tick: 0,
            ws_connected: false,
            health: Some(initial_health),
            daemon_info: None,
            daemon_info_unsupported: false,
            daemon_clients_selected: 0,
            show_ssh_modal: false,
            ssh_modal_scroll: 0,
            ssh_modal_max_scroll: Cell::new(0),
            pending_clipboard: None,
            mode,
            tab: Tab::Stack,
            busy_label: None,
            busy_since_tick: 0,
            busy_immediate: false,
            stack_busy: false,
            toast: None,
            show_help: false,
            confirm_modal: None,
            setup_recovery: None,
            show_recovery_modal: false,
            setup_warnings: Vec::new(),
            wizard_generation: 0,
            verifying: false,
            applying: false,
            wizard_form: None,
            settings_form: None,
            settings_focus_sidebar: false,
            stack_status: None,
            stack_selected: 0,
            logs_view: None,
            sources: SourcesState::default(),
            activity: ActivityState::default(),
            daemon_service_installed: cli::daemon_service_installed(),
            client,
            tx,
        }
    }

    pub fn bootstrap(&mut self) {
        self.fetch_setup_status();
        self.fetch_daemon_info();
        match self.mode {
            Mode::SetupWizard => {
                self.fetch_schema(true, None);
            }
            Mode::Dashboard => {
                self.fetch_stack_status();
                self.fetch_schema(false, None);
            }
            Mode::ApplyProgress(_) => {}
        }
    }

    pub fn on_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        if let Some(t) = &self.toast {
            if self.tick >= t.expires_at_tick {
                self.toast = None;
            }
        }
        // Keep uptime, session durations, and recent HTTP clients fresh while viewing Daemon.
        if matches!(self.mode, Mode::Dashboard)
            && self.tab == Tab::Daemon
            && !self.daemon_info_unsupported
            && self.tick.is_multiple_of(80)
        {
            self.fetch_daemon_info();
        }
    }

    pub fn set_busy(&mut self, label: impl Into<String>, immediate: bool) {
        self.busy_label = Some(label.into());
        self.busy_since_tick = self.tick;
        self.busy_immediate = immediate;
    }

    pub fn clear_busy(&mut self) {
        self.busy_label = None;
        self.busy_immediate = false;
    }

    /// Suppresses brief sub-240ms loading indicators on fast local calls so the
    /// UI never flickers when stepping through the wizard or reloading.
    pub fn visible_busy_label(&self) -> Option<&str> {
        let label = self.busy_label.as_deref()?;
        if self.busy_immediate || self.tick.saturating_sub(self.busy_since_tick) >= 2 {
            Some(label)
        } else {
            None
        }
    }

    pub fn show_toast(&mut self, message: impl Into<String>, level: ToastLevel) {
        let duration_ticks = match level {
            ToastLevel::Info => 40,
            ToastLevel::Warn | ToastLevel::Error => 70,
        };
        self.toast = Some(Toast {
            message: message.into(),
            level,
            expires_at_tick: self.tick.saturating_add(duration_ticks),
        });
    }

    pub fn has_unsaved_changes(&self) -> bool {
        self.settings_form.as_ref().is_some_and(SchemaForm::is_dirty) || self.sources.has_any_dirty()
    }

    pub fn stack_any_active(&self) -> bool {
        self.stack_status.as_ref().is_some_and(|st| {
            st.ready_count > 0
                || st
                    .services
                    .iter()
                    .any(|s| matches!(s.state.as_str(), "running" | "healthy" | "starting"))
        })
    }

    pub fn stack_all_ready(&self) -> bool {
        self.stack_status
            .as_ref()
            .is_some_and(|st| st.total_count > 0 && st.ready_count == st.total_count)
    }

    pub fn stack_any_starting(&self) -> bool {
        self.stack_status
            .as_ref()
            .is_some_and(|st| st.services.iter().any(|s| s.state == "starting"))
    }

    pub fn service_state(&self, id: &str) -> Option<&str> {
        self.stack_status
            .as_ref()?
            .services
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.state.as_str())
    }

    pub fn service_ready(&self, id: &str) -> bool {
        self.stack_status
            .as_ref()
            .is_some_and(|st| st.services.iter().any(|s| s.id == id && s.ready))
    }

    pub fn activity_services_ready(&self) -> bool {
        self.service_ready("qbittorrent")
            || self.service_ready("radarr")
            || self.service_ready("sonarr")
    }

    pub fn activity_services_starting(&self) -> bool {
        ["qbittorrent", "radarr", "sonarr", "gluetun"]
            .iter()
            .any(|id| self.service_state(id) == Some("starting"))
    }

    fn spawn<F>(&self, fut: F)
    where
        F: std::future::Future<Output = AppMsg> + Send + 'static,
    {
        if let Some(tx) = &self.tx {
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = tx.send(fut.await);
            });
        }
    }

    fn fetch_health(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn(async move { AppMsg::HealthLoaded(client.health(false).await) });
    }

    fn fetch_daemon_info(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn(async move { AppMsg::DaemonInfoLoaded(client.daemon_info().await) });
    }

    fn fetch_setup_status(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn(async move { AppMsg::SetupStatusLoaded(client.setup_status().await) });
    }

    fn enter_wizard(&mut self, replace_id: Option<String>) {
        self.cancel_verification();
        self.mode = Mode::SetupWizard;
        self.wizard_generation += 1;
        // Both views use the same schema. Start from its defaults, never the previous draft.
        self.wizard_form = self
            .settings_form
            .as_ref()
            .filter(|_| replace_id.is_none())
            .map(|f| SchemaForm::from_schema(f.schema.clone(), false, f.replace_id.clone()));
        if self.wizard_form.is_none() {
            self.fetch_schema(true, replace_id);
        }
    }

    fn leave_wizard(&mut self) {
        self.cancel_verification();
        self.wizard_generation += 1;
        self.wizard_form = None;
        self.mode = Mode::Dashboard;
        if self.stack_status.is_none() {
            self.fetch_stack_status();
        }
    }

    fn cancel_verification(&mut self) {
        if self.verifying {
            self.wizard_generation += 1;
            self.verifying = false;
            self.clear_busy();
        }
    }

    fn fetch_schema(&self, for_wizard: bool, replace_id: Option<String>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let generation = self.wizard_generation;
        self.spawn(async move {
            let result = client.setup_schema().await;
            AppMsg::SchemaLoaded {
                generation,
                for_wizard,
                replace_id,
                result,
            }
        });
    }

    fn fetch_stack_status(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn(async move { AppMsg::StackStatusLoaded(client.stack_status().await) });
    }

    fn trigger_stack_action(&mut self, action: &'static str) {
        if self.stack_busy {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.stack_busy = true;
        self.set_busy(
            match action {
                "start" => "Starting services…",
                "stop" => "Stopping services…",
                "restart" => "Restarting services…",
                _ => "Updating services…",
            },
            true,
        );
        self.spawn(async move {
            let result = client.stack_action(action).await;
            AppMsg::StackActionDone {
                action: action.to_string(),
                result,
            }
        });
    }

    fn open_selected_service(&mut self) {
        let Some(service) = self
            .stack_status
            .as_ref()
            .and_then(|s| s.services.get(self.stack_selected))
        else {
            self.show_toast("Select a service first", ToastLevel::Warn);
            return;
        };
        let Some(url) = service.ui_url.as_deref() else {
            self.show_toast("This service has no web UI", ToastLevel::Warn);
            return;
        };
        if std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some() {
            self.show_toast(
                format!("Over SSH: open 5:Daemon and press 't' for SSH tunnel, then open {url}"),
                ToastLevel::Info,
            );
            return;
        }
        let url = url.to_owned();
        self.spawn(async move { AppMsg::BrowserOpened(open_browser(&url).await) });
    }

    fn open_selected_service_logs(&mut self) {
        let Some(st) = &self.stack_status else {
            return;
        };
        let Some(svc) = st.services.get(self.stack_selected) else {
            return;
        };
        let service_id = svc.id.clone();
        let service_name = svc.name.clone();
        self.logs_view = Some(LogsViewState {
            service_id: service_id.clone(),
            service_name,
            tail: 300,
            lines: Vec::new(),
            scroll: 0,
            follow_bottom: true,
            last_max_scroll: Cell::new(0),
            loading: true,
            error: None,
        });
        self.fetch_logs(&service_id, 300);
    }

    fn fetch_logs(&self, service_id: &str, tail: u32) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let sid = service_id.to_string();
        self.spawn(async move {
            let result = client.service_logs(&sid, tail).await;
            AppMsg::LogsLoaded {
                service_id: sid,
                result,
            }
        });
    }

    fn fetch_indexers(&mut self, query: Option<String>, sync_selected: bool) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.set_busy("Loading indexers…", false);
        self.spawn(async move {
            let result = client.list_indexers(query.as_deref()).await;
            AppMsg::IndexersLoaded {
                sync_selected,
                result,
            }
        });
    }

    fn fetch_providers(&mut self, query: Option<String>, sync_selected: bool) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.set_busy("Loading subtitle providers…", false);
        self.spawn(async move {
            let result = client.list_subtitle_providers(query.as_deref()).await;
            AppMsg::ProvidersLoaded {
                sync_selected,
                result,
            }
        });
    }

    fn fetch_activity(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.activity.loaded = true;
        let c1 = client.clone();
        self.spawn(async move { AppMsg::DownloadsLoaded(c1.list_downloads().await) });
        let c2 = client.clone();
        self.spawn(async move { AppMsg::RequestsLoaded(c2.list_requests().await) });
        self.spawn(async move { AppMsg::LimitsLoaded(client.get_transfer_limits().await) });
    }

    fn verify_and_advance_wizard(&mut self) {
        if self.verifying || self.applying {
            return;
        }
        let Some(form) = self.wizard_form.as_mut() else {
            return;
        };
        let Some(step) = form.current_step().cloned() else {
            return;
        };
        let answers = form.submission_answers();
        let local_errs =
            assemblrr_core::setup::validator::validate_answers(&form.schema, &answers, Some(&step.id));
        if !local_errs.is_empty() {
            form.set_field_errors(local_errs);
            form.banner = Some(("Please fix highlighted fields before continuing.".into(), false));
            return;
        }
        form.field_errors.clear();
        form.banner = None;

        if step.verify_endpoint.is_some() {
            let Some(client) = self.client.clone() else {
                self.advance_wizard_step();
                return;
            };
            self.verifying = true;
            let generation = self.wizard_generation;
            self.set_busy(format!("Checking {}…", step.title), false);
            let step_id = step.id.clone();
            self.spawn(async move {
                let result = client.verify_step(&step_id, answers).await;
                AppMsg::StepVerified {
                    generation,
                    result,
                }
            });
        } else {
            self.advance_wizard_step();
        }
    }

    fn advance_wizard_step(&mut self) {
        let Some(form) = self.wizard_form.as_mut() else {
            return;
        };
        if form.step_idx + 1 < form.schema.steps.len() {
            form.select_step(form.step_idx + 1);
        } else {
            form.review_step = true;
            form.review_selected = 0;
            form.banner = None;
        }
    }

    fn submit_form(&mut self, from_wizard: bool) {
        let form = if from_wizard {
            self.wizard_form.as_mut()
        } else {
            self.settings_form.as_mut()
        };
        let Some(form) = form else {
            return;
        };
        let answers = form.submission_answers();
        let errs = assemblrr_core::setup::validator::validate_answers(&form.schema, &answers, None);
        if !errs.is_empty() {
            let first_field = errs[0].field_id.clone();
            form.set_field_errors(errs);
            if let Some(step_idx) = form
                .schema
                .steps
                .iter()
                .position(|s| s.fields.iter().any(|f| f.id == first_field))
            {
                form.select_step(step_idx);
            }
            form.banner = Some(("Please fix highlighted fields before applying.".into(), false));
            return;
        }
        let replace_id = form.replace_id.clone();
        let Some(client) = self.client.clone() else {
            return;
        };
        self.applying = true;
        self.set_busy("Applying changes…", true);
        self.spawn(async move {
            let result = client.apply_setup(answers, replace_id).await;
            AppMsg::SetupApplyStarted(result)
        });
    }

    fn resume_pending_setup(&mut self) {
        let Some(rec) = self.setup_recovery.clone() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        self.show_recovery_modal = false;
        self.applying = true;
        self.set_busy("Resuming setup…", true);
        self.spawn(async move {
            let result = client.resume_setup(rec.id).await;
            AppMsg::SetupApplyStarted(result)
        });
    }

    pub fn handle_msg(&mut self, msg: AppMsg) {
        match msg {
            AppMsg::HealthLoaded(Ok(h)) => {
                self.health = Some(h);
            }
            AppMsg::HealthLoaded(Err(_)) => {}
            AppMsg::DaemonInfoLoaded(Ok(info)) => {
                self.daemon_info_unsupported = false;
                if !info.clients.is_empty() && self.daemon_clients_selected >= info.clients.len() {
                    self.daemon_clients_selected = info.clients.len() - 1;
                }
                self.daemon_info = Some(info);
            }
            AppMsg::DaemonInfoLoaded(Err(err)) => {
                if err.contains("404") {
                    self.daemon_info_unsupported = true;
                }
            }
            AppMsg::SetupStatusLoaded(Ok(st)) => {
                self.setup_recovery = st.pending.clone();
                if st.running {
                    if !matches!(self.mode, Mode::ApplyProgress(_)) {
                        self.mode = Mode::ApplyProgress(ApplyProgressState {
                            phase: "running".into(),
                            message: "Applying configuration changes…".into(),
                            progress_percent: 15,
                            ..Default::default()
                        });
                    }
                    self.show_recovery_modal = false;
                } else if st.pending.is_some() && !matches!(self.mode, Mode::ApplyProgress(_)) {
                    self.show_recovery_modal = true;
                }
            }
            AppMsg::SetupStatusLoaded(Err(_)) => {}
            AppMsg::BrowserOpened(result) => {
                if let Err(message) = result {
                    self.show_toast(message, ToastLevel::Error);
                }
            }
            AppMsg::SchemaLoaded {
                generation,
                for_wizard,
                replace_id,
                result,
            } => {
                if for_wizard
                    && (generation != self.wizard_generation
                        || !matches!(self.mode, Mode::SetupWizard))
                {
                    return;
                }
                match result {
                    Ok(schema) => {
                        if for_wizard {
                            if schema.installed && self.settings_form.is_none() {
                                self.settings_form = Some(SchemaForm::from_schema(
                                    schema.clone(),
                                    true,
                                    replace_id.clone(),
                                ));
                            }
                            self.wizard_form =
                                Some(SchemaForm::from_schema(schema, false, replace_id));
                        } else {
                            self.settings_form =
                                Some(SchemaForm::from_schema(schema, true, replace_id));
                        }
                    }
                    Err(e) => {
                        self.show_toast(format!("Couldn't load settings: {e}"), ToastLevel::Error)
                    }
                }
            }
            AppMsg::StepVerified { generation, result } => {
                if generation != self.wizard_generation || !self.verifying {
                    return;
                }
                self.verifying = false;
                self.clear_busy();
                match result {
                    Ok(resp) => {
                        if resp.ok {
                            self.advance_wizard_step();
                        } else if let Some(form) = self.wizard_form.as_mut() {
                            form.set_field_errors(resp.field_errors);
                            form.banner = Some((resp.message, false));
                        }
                    }
                    Err(e) => {
                        if let Some(form) = self.wizard_form.as_mut() {
                            form.banner = Some((e, false));
                        }
                    }
                }
            }
            AppMsg::SetupApplyStarted(result) => {
                self.applying = false;
                self.clear_busy();
                match result {
                    Ok(resp) => {
                        if resp.accepted {
                            self.show_recovery_modal = false;
                            self.mode = Mode::ApplyProgress(ApplyProgressState {
                                message: if resp.already_running {
                                    "Configuration is already being applied…".to_string()
                                } else {
                                    "Starting configuration…".to_string()
                                },
                                ..Default::default()
                            });
                        }
                    }
                    Err(e) => {
                        self.show_toast(e, ToastLevel::Error);
                        self.fetch_setup_status();
                    }
                }
            }
            AppMsg::StackStatusLoaded(result) => match result {
                Ok(st) => {
                    if !st.services.is_empty() && self.stack_selected >= st.services.len() {
                        self.stack_selected = st.services.len() - 1;
                    }
                    self.stack_status = Some(st);
                }
                Err(e) => self.show_toast(e, ToastLevel::Error),
            },
            AppMsg::StackActionDone { action, result } => {
                self.stack_busy = false;
                self.clear_busy();
                match result {
                    Ok(res) => {
                        let any_starting =
                            res.status.services.iter().any(|s| s.state == "starting");
                        self.stack_status = Some(res.status);
                        let msg = match action.as_str() {
                            "start" if any_starting => {
                                "Services starting — waiting for health checks…"
                            }
                            "start" => "All services started",
                            "stop" => "Services stopped",
                            "restart" if any_starting => {
                                "Services restarting — waiting for health checks…"
                            }
                            "restart" => "Services restarted",
                            _ => "Done",
                        };
                        self.show_toast(msg, ToastLevel::Info);
                        if action == "stop" {
                            self.sources.prowlarr_ready = false;
                            self.sources.bazarr_ready = false;
                            self.sources.searching = false;
                            self.activity.limits_available = false;
                            self.activity.downloads.clear();
                            self.activity.requests = PendingRequestsResponse::default();
                        }
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::LogsLoaded { service_id, result } => {
                if let Some(logs) = self.logs_view.as_mut() {
                    if logs.service_id == service_id {
                        logs.loading = false;
                        match result {
                            Ok(resp) => {
                                logs.error = None;
                                logs.lines = resp.logs.lines().map(ToOwned::to_owned).collect();
                                logs.follow_bottom = true;
                            }
                            Err(e) => logs.error = Some(e),
                        }
                    }
                }
            }
            AppMsg::IndexersLoaded {
                sync_selected,
                result,
            } => {
                self.clear_busy();
                match result {
                    Ok(resp) => {
                        self.sources.prowlarr_ready = resp.prowlarr_ready;
                        if !resp.prowlarr_ready {
                            self.sources.searching = false;
                        }
                        if sync_selected && resp.prowlarr_ready {
                            self.sources.selected_indexers = resp
                                .indexers
                                .iter()
                                .filter(|i| i.configured && i.enabled)
                                .map(|i| i.name.clone())
                                .collect();
                            self.sources.dirty_indexers = false;
                        }
                        self.sources.indexers = resp.indexers;
                        self.sources.loaded_indexers = true;
                        if !self.sources.indexers.is_empty() {
                            self.sources.indexers_cursor = self
                                .sources
                                .indexers_cursor
                                .min(self.sources.indexers.len() - 1);
                        } else {
                            self.sources.indexers_cursor = 0;
                        }
                    }
                    Err(e) => {
                        self.sources.prowlarr_ready = false;
                        self.sources.searching = false;
                        self.show_toast(e, ToastLevel::Error);
                    }
                }
            }
            AppMsg::IndexersSaved(result) => {
                self.clear_busy();
                match result {
                    Ok(resp) => {
                        self.sources.dirty_indexers = false;
                        let msg = if resp.warnings.is_empty() {
                            format!(
                                "Indexers saved ({} enabled, +{} / -{})",
                                resp.enabled_count,
                                resp.added.len(),
                                resp.removed.len()
                            )
                        } else {
                            format!("Saved with warning: {}", resp.warnings.join("; "))
                        };
                        self.show_toast(
                            msg,
                            if resp.warnings.is_empty() {
                                ToastLevel::Info
                            } else {
                                ToastLevel::Warn
                            },
                        );
                        let q = (!self.sources.indexers_query.value.trim().is_empty())
                            .then(|| self.sources.indexers_query.value.clone());
                        self.fetch_indexers(q, true);
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::ProvidersLoaded {
                sync_selected,
                result,
            } => {
                self.clear_busy();
                match result {
                    Ok(resp) => {
                        self.sources.bazarr_ready = resp.bazarr_ready;
                        if !resp.bazarr_ready {
                            self.sources.searching = false;
                        }
                        if sync_selected && resp.bazarr_ready {
                            self.sources.selected_providers = resp
                                .providers
                                .iter()
                                .filter(|p| p.enabled)
                                .map(|p| p.name.clone())
                                .collect();
                            self.sources.dirty_providers = false;
                        }
                        self.sources.providers = resp.providers;
                        self.sources.loaded_providers = true;
                        if !self.sources.providers.is_empty() {
                            self.sources.providers_cursor = self
                                .sources
                                .providers_cursor
                                .min(self.sources.providers.len() - 1);
                        } else {
                            self.sources.providers_cursor = 0;
                        }
                    }
                    Err(e) => {
                        self.sources.bazarr_ready = false;
                        self.sources.searching = false;
                        self.show_toast(e, ToastLevel::Error);
                    }
                }
            }
            AppMsg::ProvidersSaved(result) => {
                self.clear_busy();
                match result {
                    Ok(resp) => {
                        self.sources.dirty_providers = false;
                        self.show_toast(
                            format!("Subtitle providers saved ({} enabled)", resp.enabled_count),
                            ToastLevel::Info,
                        );
                        let q = (!self.sources.providers_query.value.trim().is_empty())
                            .then(|| self.sources.providers_query.value.clone());
                        self.fetch_providers(q, true);
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::DownloadsLoaded(result) => match result {
                Ok(resp) => {
                    self.activity.downloads_error = None;
                    self.activity.downloads = resp.downloads;
                    if !self.activity.downloads.is_empty() {
                        self.activity.dl_cursor = self
                            .activity
                            .dl_cursor
                            .min(self.activity.downloads.len() - 1);
                    } else {
                        self.activity.dl_cursor = 0;
                    }
                }
                Err(e) => {
                    self.activity.downloads.clear();
                    self.activity.downloads_error = Some(e);
                }
            },
            AppMsg::RequestsLoaded(result) => match result {
                Ok(resp) => {
                    self.activity.requests_error = None;
                    self.activity.requests = resp;
                    if !self.activity.requests.requests.is_empty() {
                        self.activity.req_cursor = self
                            .activity
                            .req_cursor
                            .min(self.activity.requests.requests.len() - 1);
                    } else {
                        self.activity.req_cursor = 0;
                    }
                }
                Err(e) => {
                    self.activity.requests = PendingRequestsResponse::default();
                    self.activity.requests_error = Some(e);
                }
            },
            AppMsg::LimitsLoaded(result) => match result {
                Ok(limits) => {
                    self.activity.limits = limits;
                    self.activity.limits_available = self.service_ready("qbittorrent")
                        || self.stack_status.is_none();
                }
                Err(_) => {
                    self.activity.limits_available = false;
                }
            },
            AppMsg::LimitsSaved(result) => {
                self.clear_busy();
                match result {
                    Ok(limits) => {
                        self.activity.limits = limits;
                        self.activity.limits_available = true;
                        self.show_toast("Speed limits updated", ToastLevel::Info);
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::RequestRetried(result) => {
                self.clear_busy();
                match result {
                    Ok(res) => {
                        self.show_toast(res.message, ToastLevel::Info);
                        self.fetch_activity();
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::RequestCancelled(result) => {
                self.clear_busy();
                match result {
                    Ok(res) => {
                        self.show_toast(res.message, ToastLevel::Info);
                        self.fetch_activity();
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::DaemonServiceChanged { installed, result } => {
                self.clear_busy();
                match result {
                    Ok(()) => {
                        self.daemon_service_installed = installed;
                        self.show_toast(
                            if installed {
                                "Auto-start enabled"
                            } else {
                                "Auto-start removed (daemon kept running)"
                            },
                            ToastLevel::Info,
                        );
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::Ws(WsConnectionEvent::Connected) => {
                self.ws_connected = true;
                self.fetch_setup_status();
                self.fetch_daemon_info();
                if matches!(self.mode, Mode::Dashboard) {
                    self.fetch_stack_status();
                }
            }
            AppMsg::Ws(WsConnectionEvent::Disconnected) => {
                self.ws_connected = false;
            }
            AppMsg::Ws(WsConnectionEvent::Event(ev)) => self.handle_ws_event(ev),
        }
    }

    fn handle_ws_event(&mut self, ev: WsEvent) {
        match ev {
            WsEvent::SetupPhase {
                phase,
                message,
                progress_percent,
            } => {
                if let Mode::ApplyProgress(p) = &mut self.mode {
                    p.phase = phase;
                    p.message = message;
                    p.progress_percent = progress_percent;
                }
            }
            WsEvent::SetupService {
                service,
                state,
                detail,
            } => {
                if let Mode::ApplyProgress(p) = &mut self.mode {
                    p.services.insert(service, (state, detail));
                }
            }
            WsEvent::SetupDone {
                installed,
                warnings,
            } => {
                self.setup_warnings = warnings.clone();
                if let Mode::ApplyProgress(p) = &mut self.mode {
                    p.done = true;
                    p.progress_percent = 100;
                    p.phase = "complete".into();
                    p.message = if warnings.is_empty() {
                        "Everything is configured and ready.".into()
                    } else {
                        format!("Finished with {} warning(s).", warnings.len())
                    };
                    p.warnings = warnings;
                }
                if installed {
                    if let Some(h) = self.health.as_mut() {
                        h.installed = true;
                    }
                }
                self.fetch_health();
                self.fetch_setup_status();
                self.fetch_stack_status();
                self.settings_form = None;
                self.wizard_form = None;
                self.fetch_schema(false, None);
            }
            WsEvent::SetupError { message } => {
                if let Mode::ApplyProgress(p) = &mut self.mode {
                    p.error = Some(message.clone());
                    p.message = "Couldn't finish applying configuration.".into();
                }
                self.show_toast(message, ToastLevel::Error);
                self.fetch_setup_status();
            }
            WsEvent::StackHealth {
                services,
                health_issues,
            } => {
                let prev_prowlarr_ready = self.service_ready("prowlarr");
                let prev_bazarr_ready = self.service_ready("bazarr");
                let prev_qbit_ready = self.service_ready("qbittorrent");

                let ready_count = services.iter().filter(|s| s.ready).count();
                let total_count = services.len();
                let now_prowlarr_ready = services.iter().any(|s| s.id == "prowlarr" && s.ready);
                let now_bazarr_ready = services.iter().any(|s| s.id == "bazarr" && s.ready);
                let now_qbit_ready = services.iter().any(|s| s.id == "qbittorrent" && s.ready);

                if let Some(st) = self.stack_status.as_mut() {
                    st.services = services;
                    st.ready_count = ready_count;
                    st.total_count = total_count;
                    st.health_issues = health_issues;
                }

                // Auto-reload Sources when Prowlarr or Bazarr finishes starting
                if !now_prowlarr_ready {
                    self.sources.prowlarr_ready = false;
                    if self.sources.kind == SourcesKind::Indexers {
                        self.sources.searching = false;
                    }
                } else if !prev_prowlarr_ready
                    && (self.tab == Tab::Sources || self.sources.loaded_indexers)
                {
                    let q = (!self.sources.indexers_query.value.trim().is_empty())
                        .then(|| self.sources.indexers_query.value.clone());
                    let sync = !self.sources.dirty_indexers;
                    self.fetch_indexers(q, sync);
                }

                if !now_bazarr_ready {
                    self.sources.bazarr_ready = false;
                    if self.sources.kind == SourcesKind::SubtitleProviders {
                        self.sources.searching = false;
                    }
                } else if !prev_bazarr_ready
                    && (self.tab == Tab::Sources || self.sources.loaded_providers)
                {
                    let q = (!self.sources.providers_query.value.trim().is_empty())
                        .then(|| self.sources.providers_query.value.clone());
                    let sync = !self.sources.dirty_providers;
                    self.fetch_providers(q, sync);
                }

                // Auto-reload Activity when qBittorrent / *arr comes back online
                if !now_qbit_ready {
                    self.activity.limits_available = false;
                } else if !prev_qbit_ready && (self.tab == Tab::Activity || self.activity.loaded) {
                    self.fetch_activity();
                }
            }
            WsEvent::ClientsChanged { clients } => {
                self.daemon_info_unsupported = false;
                if let Some(info) = self.daemon_info.as_mut() {
                    info.clients = clients;
                    if !info.clients.is_empty()
                        && self.daemon_clients_selected >= info.clients.len()
                    {
                        self.daemon_clients_selected = info.clients.len() - 1;
                    }
                } else {
                    self.fetch_daemon_info();
                }
            }
            WsEvent::DownloadProgress { downloads } => {
                self.activity.downloads_error = None;
                self.activity.downloads = downloads;
            }
            WsEvent::LibraryChanged {} => {
                if self.activity.loaded {
                    self.fetch_activity();
                }
            }
            WsEvent::MediaReady { title, .. } => {
                self.show_toast(format!("Ready to watch: {title}"), ToastLevel::Info);
                if self.activity.loaded {
                    self.fetch_activity();
                }
            }
            WsEvent::ProfileChanged { .. } => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.request_quit();
            return;
        }

        if self.applying {
            return;
        }

        if self.show_help {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')
            ) {
                self.show_help = false;
            }
            return;
        }

        if self.show_ssh_modal {
            match key.code {
                KeyCode::Esc | KeyCode::Char('t') | KeyCode::Char('q') => {
                    self.show_ssh_modal = false;
                }
                KeyCode::Char('c') | KeyCode::Enter => {
                    let cmd = crate::tui::ui::system::build_ssh_tunnel_command(self);
                    self.pending_clipboard = Some(cmd);
                    self.show_toast("Copied SSH tunnel command to clipboard", ToastLevel::Info);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let max = self.ssh_modal_max_scroll.get();
                    self.ssh_modal_scroll = self.ssh_modal_scroll.saturating_add(1).min(max);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.ssh_modal_scroll = self.ssh_modal_scroll.saturating_sub(1);
                }
                KeyCode::PageDown => {
                    let max = self.ssh_modal_max_scroll.get();
                    self.ssh_modal_scroll = self.ssh_modal_scroll.saturating_add(6).min(max);
                }
                KeyCode::PageUp => {
                    self.ssh_modal_scroll = self.ssh_modal_scroll.saturating_sub(6);
                }
                _ => {}
            }
            return;
        }

        if let Some(confirm) = self.confirm_modal.clone() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    self.confirm_modal = None;
                    self.execute_confirm(confirm.kind);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.confirm_modal = None;
                }
                _ => {}
            }
            return;
        }

        if self.show_recovery_modal && self.setup_recovery.is_some() {
            match key.code {
                KeyCode::Char('r') | KeyCode::Char('R') | KeyCode::Enter => {
                    self.resume_pending_setup();
                }
                KeyCode::Char('e') | KeyCode::Char('E') => {
                    let id = self.setup_recovery.as_ref().map(|r| r.id.clone());
                    self.show_recovery_modal = false;
                    let installed = self.health.as_ref().is_some_and(|h| h.installed);
                    if installed {
                        self.mode = Mode::Dashboard;
                        self.tab = Tab::Settings;
                        self.fetch_schema(false, id);
                    } else {
                        self.enter_wizard(id);
                    }
                }
                KeyCode::Esc => {
                    self.show_recovery_modal = false;
                }
                _ => {}
            }
            return;
        }

        match &self.mode {
            Mode::SetupWizard => self.handle_wizard_key(key),
            Mode::ApplyProgress(_) => self.handle_progress_key(key),
            Mode::Dashboard => self.handle_dashboard_key(key),
        }
    }

    fn request_quit(&mut self) {
        if self.has_unsaved_changes()
            || (matches!(self.mode, Mode::SetupWizard)
                && self.wizard_form.as_ref().is_some_and(SchemaForm::is_dirty))
        {
            self.confirm_modal = Some(ConfirmAction {
                title: "Unsaved Changes".into(),
                prompt: "You have unsaved changes. Quit without saving?".into(),
                kind: ConfirmKind::QuitWithUnsaved,
            });
        } else {
            self.should_quit = true;
        }
    }

    fn execute_confirm(&mut self, kind: ConfirmKind) {
        match kind {
            ConfirmKind::StopStack => self.trigger_stack_action("stop"),
            ConfirmKind::CancelRequest { id } => {
                if let Some(client) = self.client.clone() {
                    self.set_busy("Cancelling…", true);
                    self.spawn(async move {
                        AppMsg::RequestCancelled(client.cancel_request(&id).await)
                    });
                }
            }
            ConfirmKind::DiscardSettings => {
                if let Some(form) = self.settings_form.as_mut() {
                    form.discard();
                    self.show_toast("Discarded unsaved changes", ToastLevel::Info);
                }
            }
            ConfirmKind::LeaveWizard => self.leave_wizard(),
            ConfirmKind::QuitWithUnsaved => {
                self.should_quit = true;
            }
        }
    }

    fn handle_progress_key(&mut self, key: KeyEvent) {
        let (done, has_error) = match &self.mode {
            Mode::ApplyProgress(p) => (p.done, p.error.is_some()),
            _ => return,
        };
        match key.code {
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Enter | KeyCode::Esc if done || has_error => {
                if self.health.as_ref().is_some_and(|h| h.installed) || done {
                    self.mode = Mode::Dashboard;
                    self.tab = Tab::Stack;
                    self.fetch_stack_status();
                } else {
                    self.enter_wizard(self.setup_recovery.as_ref().map(|r| r.id.clone()));
                }
            }
            KeyCode::Char('r') if has_error && self.setup_recovery.is_some() => {
                self.resume_pending_setup();
            }
            KeyCode::Char('e') if has_error => {
                let id = self.setup_recovery.as_ref().map(|r| r.id.clone());
                if self.health.as_ref().is_some_and(|h| h.installed) {
                    self.mode = Mode::Dashboard;
                    self.tab = Tab::Settings;
                    self.fetch_schema(false, id);
                } else {
                    self.enter_wizard(id);
                }
            }
            _ => {}
        }
    }

    fn handle_text_input_key(input: &mut TextInput, key: KeyEvent, digits_only: bool) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('a') => {
                    input.move_home();
                    return true;
                }
                KeyCode::Char('e') => {
                    input.move_end();
                    return true;
                }
                KeyCode::Char('u') => {
                    input.clear_to_start();
                    return true;
                }
                KeyCode::Char('w') => {
                    input.delete_word_back();
                    return true;
                }
                _ => return false,
            }
        }
        match key.code {
            KeyCode::Left => {
                input.move_left();
                true
            }
            KeyCode::Right => {
                input.move_right();
                true
            }
            KeyCode::Home => {
                input.move_home();
                true
            }
            KeyCode::End => {
                input.move_end();
                true
            }
            KeyCode::Backspace => {
                input.backspace();
                true
            }
            KeyCode::Delete => {
                input.delete();
                true
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::ALT)
                    && (!digits_only || c.is_ascii_digit()) =>
            {
                input.insert_char(c);
                true
            }
            _ => false,
        }
    }

    fn handle_form_input(form: &mut SchemaForm, key: KeyEvent) -> bool {
        if let Some((kind, _)) = form.picker.clone() {
            match key.code {
                KeyCode::Esc => form.picker = None,
                KeyCode::Down | KeyCode::Char('j') => form.picker_move(1),
                KeyCode::Up | KeyCode::Char('k') => form.picker_move(-1),
                KeyCode::Char(' ') => form.picker_toggle_or_select(),
                KeyCode::Enter => {
                    if kind == PickerKind::MultiSelect {
                        form.picker = None;
                    } else {
                        form.picker_toggle_or_select();
                    }
                }
                _ => {}
            }
            return true;
        }

        if form.editing_text {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
                form.reveal_secret = !form.reveal_secret;
                return true;
            }
            match key.code {
                KeyCode::Enter => form.commit_text_edit(),
                KeyCode::Esc => form.cancel_text_edit(),
                _ => {
                    let _ = Self::handle_text_input_key(&mut form.text_input, key, false);
                }
            }
            return true;
        }

        false
    }

    fn handle_wizard_key(&mut self, key: KeyEvent) {
        if let Some(form) = self.wizard_form.as_mut() {
            if Self::handle_form_input(form, key) {
                return;
            }
        }
        // Handle navigation before dispatching to individual steps, including Review.
        match key.code {
            KeyCode::Char('q') => return self.request_quit(),
            KeyCode::Char('?') => {
                self.show_help = true;
                return;
            }
            KeyCode::Esc => {
                if !self.health.as_ref().is_some_and(|h| h.installed) {
                    return self.request_quit();
                }
                if self.wizard_form.as_ref().is_some_and(SchemaForm::is_dirty) {
                    self.confirm_modal = Some(ConfirmAction {
                        title: "Leave Setup".into(),
                        prompt: "Discard setup edits and return to the dashboard?".into(),
                        kind: ConfirmKind::LeaveWizard,
                    });
                } else {
                    self.leave_wizard();
                }
                return;
            }
            KeyCode::Char('p')
            | KeyCode::BackTab
            | KeyCode::Backspace
            | KeyCode::Left
            | KeyCode::Char('h') => {
                self.cancel_verification();
                if let Some(f) = self.wizard_form.as_mut() {
                    if f.review_step {
                        f.review_step = false;
                    } else if f.step_idx > 0 {
                        f.select_step(f.step_idx - 1);
                    }
                }
                return;
            }
            KeyCode::Char('R') if self.wizard_form.is_none() => {
                self.enter_wizard(self.setup_recovery.as_ref().map(|r| r.id.clone()));
                return;
            }
            _ if self.verifying => return,
            _ => {}
        }

        if let Some(form) = self.wizard_form.as_mut() {
            if form.review_step {
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => form.move_review(1),
                    KeyCode::Up | KeyCode::Char('k') => form.move_review(-1),
                    KeyCode::Enter => self.submit_form(true),
                    _ => {}
                }
                return;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
                form.reveal_secret = !form.reveal_secret;
                return;
            }
        }

        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(f) = self.wizard_form.as_mut() {
                    f.move_field(1);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(f) = self.wizard_form.as_mut() {
                    f.move_field(-1);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(f) = self.wizard_form.as_mut() {
                    f.start_edit_selected();
                }
            }
            KeyCode::Char('a') => {
                if let Some(f) = self.wizard_form.as_mut() {
                    f.show_advanced = !f.show_advanced;
                    f.clamp_field_idx();
                }
            }
            KeyCode::Char('d') => {
                if let Some(f) = self.wizard_form.as_mut() {
                    if !f.open_disk_picker() {
                        self.show_toast(
                            "Select Media Library Path to pick a mounted disk",
                            ToastLevel::Warn,
                        );
                    }
                }
            }
            KeyCode::Char('n') | KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.verify_and_advance_wizard()
            }
            _ => {}
        }
    }

    fn handle_dashboard_key(&mut self, key: KeyEvent) {
        if self.tab == Tab::Stack && self.logs_view.is_some() {
            self.handle_logs_key(key);
            return;
        }
        if self.tab == Tab::Settings {
            if let Some(form) = self.settings_form.as_mut() {
                if Self::handle_form_input(form, key) {
                    return;
                }
            }
        }
        if self.tab == Tab::Sources && self.sources.searching {
            self.handle_sources_search_key(key);
            return;
        }
        if self.tab == Tab::Activity && self.activity.limits_modal.is_some() {
            self.handle_limits_modal_key(key);
            return;
        }

        // Global Dashboard shortcuts (Tab/Shift+Tab are reserved for sub-menus & panes!)
        match key.code {
            KeyCode::Char('q') => {
                self.request_quit();
                return;
            }
            KeyCode::Char('?') => {
                self.show_help = true;
                return;
            }
            KeyCode::Char('w') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self
                    .settings_form
                    .as_ref()
                    .is_some_and(SchemaForm::is_dirty)
                {
                    self.show_toast(
                        "Apply or discard your Settings edits before setup",
                        ToastLevel::Warn,
                    );
                } else {
                    self.enter_wizard(self.setup_recovery.as_ref().map(|r| r.id.clone()));
                }
                return;
            }
            KeyCode::Char('1') => {
                self.switch_tab(Tab::Stack);
                return;
            }
            KeyCode::Char('2') => {
                self.switch_tab(Tab::Settings);
                return;
            }
            KeyCode::Char('3') => {
                self.switch_tab(Tab::Sources);
                return;
            }
            KeyCode::Char('4') => {
                self.switch_tab(Tab::Activity);
                return;
            }
            KeyCode::Char('5') => {
                self.switch_tab(Tab::Daemon);
                return;
            }
            KeyCode::Char('[') => {
                self.switch_tab(self.tab.prev());
                return;
            }
            KeyCode::Char(']') => {
                self.switch_tab(self.tab.next());
                return;
            }
            _ => {}
        }

        match self.tab {
            Tab::Stack => self.handle_stack_key(key),
            Tab::Settings => self.handle_settings_key(key),
            Tab::Sources => self.handle_sources_key(key),
            Tab::Activity => self.handle_activity_key(key),
            Tab::Daemon => self.handle_daemon_key(key),
        }
    }

    fn switch_tab(&mut self, next: Tab) {
        self.tab = next;
        match next {
            Tab::Stack => self.fetch_stack_status(),
            Tab::Settings => {
                if self.settings_form.is_none() {
                    self.fetch_schema(false, None);
                }
            }
            Tab::Sources => match self.sources.kind {
                SourcesKind::Indexers
                    if !self.sources.loaded_indexers || !self.sources.prowlarr_ready =>
                {
                    let q = (!self.sources.indexers_query.value.trim().is_empty())
                        .then(|| self.sources.indexers_query.value.clone());
                    let sync = !self.sources.dirty_indexers;
                    self.fetch_indexers(q, sync);
                }
                SourcesKind::SubtitleProviders
                    if !self.sources.loaded_providers || !self.sources.bazarr_ready =>
                {
                    let q = (!self.sources.providers_query.value.trim().is_empty())
                        .then(|| self.sources.providers_query.value.clone());
                    let sync = !self.sources.dirty_providers;
                    self.fetch_providers(q, sync);
                }
                _ => {}
            },
            Tab::Activity => self.fetch_activity(),
            Tab::Daemon => {
                self.daemon_service_installed = cli::daemon_service_installed();
                self.fetch_health();
                self.fetch_daemon_info();
            }
        }
    }

    fn handle_stack_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(st) = &self.stack_status {
                    if !st.services.is_empty() {
                        self.stack_selected = (self.stack_selected + 1) % st.services.len();
                    }
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(st) = &self.stack_status {
                    if !st.services.is_empty() {
                        self.stack_selected =
                            (self.stack_selected + st.services.len() - 1) % st.services.len();
                    }
                }
            }
            KeyCode::Enter => self.open_selected_service_logs(),
            KeyCode::Char('o') => self.open_selected_service(),
            KeyCode::Char('s') => {
                if !self.stack_busy && !self.stack_all_ready() {
                    self.trigger_stack_action("start");
                }
            }
            KeyCode::Char('x') => {
                if !self.stack_busy && self.stack_any_active() {
                    self.confirm_modal = Some(ConfirmAction {
                        title: "Stop Services".into(),
                        prompt: "Stop all media services? (The daemon will stay running.)".into(),
                        kind: ConfirmKind::StopStack,
                    });
                }
            }
            KeyCode::Char('r') => {
                if !self.stack_busy && self.stack_any_active() {
                    self.trigger_stack_action("restart");
                }
            }
            KeyCode::Char('R') => {
                self.fetch_stack_status();
                self.show_toast("Refreshing service status…", ToastLevel::Info);
            }
            _ => {}
        }
    }

    fn handle_logs_key(&mut self, key: KeyEvent) {
        let Some(logs) = self.logs_view.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.logs_view = None,
            KeyCode::Down | KeyCode::Char('j') => {
                let max = logs.last_max_scroll.get();
                if logs.follow_bottom {
                    logs.scroll = max;
                } else {
                    logs.scroll = logs.scroll.saturating_add(1).min(max);
                    if logs.scroll >= max {
                        logs.follow_bottom = true;
                    }
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let max = logs.last_max_scroll.get();
                if logs.follow_bottom {
                    logs.follow_bottom = false;
                    logs.scroll = max.saturating_sub(1);
                } else {
                    logs.scroll = logs.scroll.saturating_sub(1);
                }
            }
            KeyCode::PageDown => {
                let max = logs.last_max_scroll.get();
                if logs.follow_bottom {
                    logs.scroll = max;
                } else {
                    logs.scroll = logs.scroll.saturating_add(15).min(max);
                    if logs.scroll >= max {
                        logs.follow_bottom = true;
                    }
                }
            }
            KeyCode::PageUp => {
                let max = logs.last_max_scroll.get();
                if logs.follow_bottom {
                    logs.follow_bottom = false;
                    logs.scroll = max.saturating_sub(15);
                } else {
                    logs.scroll = logs.scroll.saturating_sub(15);
                }
            }
            KeyCode::Char('g') => {
                logs.follow_bottom = false;
                logs.scroll = 0;
            }
            KeyCode::Char('G') => {
                logs.follow_bottom = true;
                logs.scroll = logs.last_max_scroll.get();
            }
            KeyCode::Char('t') => {
                logs.tail = match logs.tail {
                    100 => 300,
                    300 => 1000,
                    _ => 100,
                };
                logs.loading = true;
                let sid = logs.service_id.clone();
                let tail = logs.tail;
                self.fetch_logs(&sid, tail);
            }
            KeyCode::Char('R') | KeyCode::Char('f') => {
                logs.loading = true;
                let sid = logs.service_id.clone();
                let tail = logs.tail;
                self.fetch_logs(&sid, tail);
            }
            _ => {}
        }
    }

    fn handle_settings_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            if self
                .settings_form
                .as_ref()
                .is_some_and(|f| f.is_dirty() || f.replace_id.is_some())
            {
                self.submit_form(false);
            } else {
                self.show_toast("No changes to save", ToastLevel::Info);
            }
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
            if let Some(f) = self.settings_form.as_mut() {
                f.reveal_secret = !f.reveal_secret;
            }
            return;
        }

        match key.code {
            KeyCode::Left | KeyCode::Char('h') => {
                self.settings_focus_sidebar = true;
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.settings_focus_sidebar = false;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.settings_focus_sidebar = !self.settings_focus_sidebar;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(f) = self.settings_form.as_mut() {
                    if self.settings_focus_sidebar {
                        let len = f.schema.steps.len();
                        if len > 0 {
                            f.select_step((f.step_idx + 1) % len);
                        }
                    } else {
                        f.move_field(1);
                    }
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(f) = self.settings_form.as_mut() {
                    if self.settings_focus_sidebar {
                        let len = f.schema.steps.len();
                        if len > 0 {
                            f.select_step((f.step_idx + len - 1) % len);
                        }
                    } else {
                        f.move_field(-1);
                    }
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if self.settings_focus_sidebar {
                    self.settings_focus_sidebar = false;
                } else if let Some(f) = self.settings_form.as_mut() {
                    f.start_edit_selected();
                }
            }
            KeyCode::Char('d') if !self.settings_focus_sidebar => {
                if let Some(f) = self.settings_form.as_mut() {
                    let _ = f.open_disk_picker();
                }
            }
            KeyCode::Char('D') => {
                if self
                    .settings_form
                    .as_ref()
                    .is_some_and(SchemaForm::is_dirty)
                {
                    self.confirm_modal = Some(ConfirmAction {
                        title: "Discard Changes".into(),
                        prompt: "Revert all unsaved settings changes?".into(),
                        kind: ConfirmKind::DiscardSettings,
                    });
                }
            }
            KeyCode::Char('R') => {
                if self
                    .settings_form
                    .as_ref()
                    .is_some_and(SchemaForm::is_dirty)
                {
                    self.show_toast("Apply or discard edits before refreshing", ToastLevel::Warn);
                } else {
                    let id = self
                        .settings_form
                        .as_ref()
                        .and_then(|f| f.replace_id.clone());
                    self.settings_form = None;
                    self.fetch_schema(false, id);
                }
            }
            _ => {}
        }
    }

    fn handle_sources_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.sources.searching = false;
            }
            KeyCode::Enter => {
                self.sources.searching = false;
                let q_str = self.sources.active_query().value.trim().to_string();
                let q = (!q_str.is_empty()).then_some(q_str);
                match self.sources.kind {
                    SourcesKind::Indexers => self.fetch_indexers(q, false),
                    SourcesKind::SubtitleProviders => self.fetch_providers(q, false),
                }
            }
            _ => {
                let _ = Self::handle_text_input_key(self.sources.active_query_mut(), key, false);
            }
        }
    }

    fn switch_sources_kind(&mut self, next: SourcesKind) {
        if self.sources.kind == next {
            return;
        }
        self.sources.kind = next;
        self.sources.searching = false;
        match next {
            SourcesKind::Indexers => {
                if !self.sources.loaded_indexers || !self.sources.prowlarr_ready {
                    let q = (!self.sources.indexers_query.value.trim().is_empty())
                        .then(|| self.sources.indexers_query.value.clone());
                    let sync = !self.sources.dirty_indexers;
                    self.fetch_indexers(q, sync);
                }
            }
            SourcesKind::SubtitleProviders => {
                if !self.sources.loaded_providers || !self.sources.bazarr_ready {
                    let q = (!self.sources.providers_query.value.trim().is_empty())
                        .then(|| self.sources.providers_query.value.clone());
                    let sync = !self.sources.dirty_providers;
                    self.fetch_providers(q, sync);
                }
            }
        }
    }

    fn handle_sources_key(&mut self, key: KeyEvent) {
        // Sub-menu navigation always works regardless of whether Prowlarr/Bazarr is ready
        match key.code {
            KeyCode::Left | KeyCode::Char('h') => {
                self.switch_sources_kind(SourcesKind::Indexers);
                return;
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.switch_sources_kind(SourcesKind::SubtitleProviders);
                return;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                let next = match self.sources.kind {
                    SourcesKind::Indexers => SourcesKind::SubtitleProviders,
                    SourcesKind::SubtitleProviders => SourcesKind::Indexers,
                };
                self.switch_sources_kind(next);
                return;
            }
            KeyCode::Char('R') => {
                let q_str = self.sources.active_query().value.trim().to_string();
                let q = (!q_str.is_empty()).then_some(q_str);
                let sync = !self.sources.active_dirty();
                match self.sources.kind {
                    SourcesKind::Indexers => self.fetch_indexers(q, sync),
                    SourcesKind::SubtitleProviders => self.fetch_providers(q, sync),
                }
                return;
            }
            _ => {}
        }

        // Guard every interactive source action when the backing service isn't ready
        if !self.sources.active_ready() {
            if key.code == KeyCode::Char('s') && !self.stack_busy && !self.stack_all_ready() {
                self.trigger_stack_action("start");
            }
            return;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            if self.sources.active_dirty() {
                self.save_sources();
            } else {
                self.show_toast("No changes to save", ToastLevel::Info);
            }
            return;
        }

        match key.code {
            KeyCode::Char('/') => {
                self.sources.searching = true;
            }
            KeyCode::Char('c') if !self.sources.active_query().value.is_empty() => {
                self.sources.active_query_mut().clear();
                match self.sources.kind {
                    SourcesKind::Indexers => self.fetch_indexers(None, false),
                    SourcesKind::SubtitleProviders => self.fetch_providers(None, false),
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = self.sources.active_len();
                if len > 0 {
                    let cur = self.sources.active_cursor_mut();
                    *cur = (*cur + 1) % len;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let len = self.sources.active_len();
                if len > 0 {
                    let cur = self.sources.active_cursor_mut();
                    *cur = (*cur + len - 1) % len;
                }
            }
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle_current_source(),
            _ => {}
        }
    }

    fn toggle_current_source(&mut self) {
        match self.sources.kind {
            SourcesKind::Indexers => {
                let Some(entry) = self.sources.indexers.get(self.sources.indexers_cursor) else {
                    return;
                };
                if let Some(pos) = self
                    .sources
                    .selected_indexers
                    .iter()
                    .position(|s| s.eq_ignore_ascii_case(&entry.name))
                {
                    self.sources.selected_indexers.remove(pos);
                } else {
                    self.sources.selected_indexers.push(entry.name.clone());
                }
                self.sources.dirty_indexers = true;
            }
            SourcesKind::SubtitleProviders => {
                let Some(entry) = self.sources.providers.get(self.sources.providers_cursor) else {
                    return;
                };
                if let Some(pos) = self
                    .sources
                    .selected_providers
                    .iter()
                    .position(|s| s.eq_ignore_ascii_case(&entry.name))
                {
                    self.sources.selected_providers.remove(pos);
                } else {
                    self.sources.selected_providers.push(entry.name.clone());
                }
                self.sources.dirty_providers = true;
            }
        }
    }

    fn save_sources(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        match self.sources.kind {
            SourcesKind::Indexers => {
                let selected = self.sources.selected_indexers.clone();
                self.set_busy("Saving indexers…", true);
                self.spawn(async move {
                    AppMsg::IndexersSaved(client.update_indexers(selected).await)
                });
            }
            SourcesKind::SubtitleProviders => {
                let selected = self.sources.selected_providers.clone();
                self.set_busy("Saving subtitle providers…", true);
                self.spawn(async move {
                    AppMsg::ProvidersSaved(client.update_subtitle_providers(selected).await)
                });
            }
        }
    }

    fn handle_activity_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('R') {
            self.fetch_activity();
            self.show_toast("Refreshing activity…", ToastLevel::Info);
            return;
        }

        if !self.activity_services_ready() && self.stack_status.is_some() {
            if key.code == KeyCode::Char('s') && !self.stack_busy && !self.stack_all_ready() {
                self.trigger_stack_action("start");
            }
            return;
        }

        match key.code {
            KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Char('h')
            | KeyCode::Char('l') => {
                self.activity.pane = match self.activity.pane {
                    ActivityPane::Downloads => ActivityPane::Requests,
                    ActivityPane::Requests => ActivityPane::Downloads,
                };
            }
            KeyCode::Char('L') if self.activity.limits_available => {
                let mut dl_kib = TextInput::default();
                dl_kib.set((self.activity.limits.download_bytes_per_sec / 1024).to_string());
                let mut ul_kib = TextInput::default();
                ul_kib.set((self.activity.limits.upload_bytes_per_sec / 1024).to_string());
                self.activity.limits_modal = Some(LimitsModalState {
                    focus: 0,
                    dl_kib,
                    ul_kib,
                });
            }
            KeyCode::Down | KeyCode::Char('j') => match self.activity.pane {
                ActivityPane::Downloads if !self.activity.downloads.is_empty() => {
                    self.activity.dl_cursor =
                        (self.activity.dl_cursor + 1) % self.activity.downloads.len();
                }
                ActivityPane::Requests if !self.activity.requests.requests.is_empty() => {
                    self.activity.req_cursor =
                        (self.activity.req_cursor + 1) % self.activity.requests.requests.len();
                }
                _ => {}
            },
            KeyCode::Up | KeyCode::Char('k') => match self.activity.pane {
                ActivityPane::Downloads if !self.activity.downloads.is_empty() => {
                    let len = self.activity.downloads.len();
                    self.activity.dl_cursor = (self.activity.dl_cursor + len - 1) % len;
                }
                ActivityPane::Requests if !self.activity.requests.requests.is_empty() => {
                    let len = self.activity.requests.requests.len();
                    self.activity.req_cursor = (self.activity.req_cursor + len - 1) % len;
                }
                _ => {}
            },
            KeyCode::Char('t') if self.activity.pane == ActivityPane::Requests => {
                if let Some(req) = self.activity.requests.requests.get(self.activity.req_cursor) {
                    if let Some(client) = self.client.clone() {
                        let id = req.request_id.clone();
                        self.set_busy(format!("Retrying search for {}…", req.title), true);
                        self.spawn(async move {
                            AppMsg::RequestRetried(client.retry_pending(&id).await)
                        });
                    }
                }
            }
            KeyCode::Char('c') => match self.activity.pane {
                ActivityPane::Downloads => {
                    if let Some(dl) = self.activity.downloads.get(self.activity.dl_cursor) {
                        self.confirm_modal = Some(ConfirmAction {
                            title: "Cancel Download".into(),
                            prompt: format!(
                                "Cancel and remove '{}' from the download queue?",
                                dl.title
                            ),
                            kind: ConfirmKind::CancelRequest {
                                id: dl.request_id.clone(),
                            },
                        });
                    }
                }
                ActivityPane::Requests => {
                    if let Some(req) = self.activity.requests.requests.get(self.activity.req_cursor)
                    {
                        self.confirm_modal = Some(ConfirmAction {
                            title: "Cancel Pending Request".into(),
                            prompt: format!(
                                "Stop monitoring '{}' (existing files are kept)?",
                                req.title
                            ),
                            kind: ConfirmKind::CancelRequest {
                                id: req.request_id.clone(),
                            },
                        });
                    }
                }
            },
            _ => {}
        }
    }

    fn handle_limits_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.activity.limits_modal.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.activity.limits_modal = None,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Down | KeyCode::Up => {
                modal.focus = 1 - modal.focus;
            }
            KeyCode::Enter => {
                let dl_kib = modal.dl_kib.value.trim().parse::<u64>().unwrap_or(0);
                let ul_kib = modal.ul_kib.value.trim().parse::<u64>().unwrap_or(0);
                self.activity.limits_modal = None;
                if let Some(client) = self.client.clone() {
                    self.set_busy("Saving speed limits…", true);
                    let limits = TransferLimits {
                        download_bytes_per_sec: dl_kib.saturating_mul(1024),
                        upload_bytes_per_sec: ul_kib.saturating_mul(1024),
                    };
                    self.spawn(async move {
                        AppMsg::LimitsSaved(client.set_transfer_limits(limits).await)
                    });
                }
            }
            _ => {
                let target = if modal.focus == 0 {
                    &mut modal.dl_kib
                } else {
                    &mut modal.ul_kib
                };
                let _ = Self::handle_text_input_key(target, key, true);
            }
        }
    }

    fn handle_daemon_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(info) = &self.daemon_info {
                    if !info.clients.is_empty() {
                        self.daemon_clients_selected =
                            (self.daemon_clients_selected + 1) % info.clients.len();
                    }
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(info) = &self.daemon_info {
                    if !info.clients.is_empty() {
                        let len = info.clients.len();
                        self.daemon_clients_selected = (self.daemon_clients_selected + len - 1) % len;
                    }
                }
            }
            KeyCode::Char('t') => {
                self.show_ssh_modal = true;
                self.ssh_modal_scroll = 0;
            }
            KeyCode::Char('c') => {
                let cmd = crate::tui::ui::system::build_ssh_tunnel_command(self);
                self.pending_clipboard = Some(cmd);
                self.show_toast("Copied SSH tunnel command to clipboard", ToastLevel::Info);
            }
            KeyCode::Char('i') if !self.daemon_service_installed && self.busy_label.is_none() => {
                let port = self.port;
                let state_dir = self
                    .client
                    .as_ref()
                    .map(|c| c.state_dir().clone())
                    .unwrap_or_else(assemblrr_core::config::Config::default_state_dir);
                self.set_busy("Enabling auto-start…", true);
                self.spawn(async move {
                    AppMsg::DaemonServiceChanged {
                        installed: true,
                        result: cli::cmd_daemon_install(port, &state_dir).await,
                    }
                });
            }
            KeyCode::Char('u') if self.daemon_service_installed && self.busy_label.is_none() => {
                let port = self.port;
                let config_path = self.config_path.clone();
                let state_dir = self
                    .client
                    .as_ref()
                    .map(|c| c.state_dir().clone())
                    .unwrap_or_else(assemblrr_core::config::Config::default_state_dir);
                self.set_busy("Removing auto-start…", true);
                self.spawn(async move {
                    AppMsg::DaemonServiceChanged {
                        installed: false,
                        result: cli::cmd_daemon_uninstall_keep_running(
                            port,
                            &config_path,
                            &state_dir,
                        )
                        .await,
                    }
                });
            }
            KeyCode::Char('R') => {
                self.daemon_service_installed = cli::daemon_service_installed();
                self.daemon_info_unsupported = false;
                self.fetch_health();
                self.fetch_daemon_info();
                self.fetch_stack_status();
                self.show_toast("Refreshed daemon info", ToastLevel::Info);
            }
            _ => {}
        }
    }
}

async fn open_browser(url: &str) -> Result<(), String> {
    use std::process::Stdio;
    use tokio::process::Command;

    let parsed = reqwest::Url::parse(url).map_err(|_| "Invalid service URL")?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return Err("Only HTTP and HTTPS service URLs can be opened".into());
    }
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut cmd = Command::new("rundll32.exe");
        cmd.arg("url.dll,FileProtocolHandler");
        cmd
    };
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = Command::new("xdg-open");
    let status = command
        .arg(parsed.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    if status.is_ok_and(|s| s.success()) {
        Ok(())
    } else {
        Err(format!("Couldn't launch browser. Open {url} manually."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assemblrr_core::setup::schema::build_setup_schema;
    use assemblrr_protocol::{PreflightReport, ServiceStatus};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn sample_health(installed: bool) -> HealthResponse {
        HealthResponse {
            version: "2.0.0-alpha.1".into(),
            installed,
            docker_available: true,
            daemon_port: 47821,
            install_dir: Some("/home/u/assemblrr".into()),
            media_dir: Some("/home/u/assemblrr-media".into()),
        }
    }

    fn sample_schema(installed: bool) -> SetupSchemaResponse {
        let mut s = build_setup_schema(
            PreflightReport {
                docker_available: true,
                docker_compose_available: true,
                detected_gpu: "intel".into(),
                disks: vec![],
                timezone: "UTC".into(),
                default_install_dir: "/home/u/assemblrr".into(),
                default_media_dir: "/home/u/assemblrr-media".into(),
            },
            None,
            false,
        );
        s.installed = installed;
        s
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn dashboard() -> App {
        let mut app = App::new(
            47821,
            PathBuf::new(),
            sample_health(true),
            false,
            None,
            None,
        );
        app.settings_form = Some(SchemaForm::from_schema(sample_schema(true), true, None));
        app
    }

    #[test]
    fn wizard_is_global_and_reopens_at_the_first_step_even_after_review() {
        let mut app = dashboard();
        for tab in Tab::ALL {
            app.tab = tab;
            app.handle_key(key(KeyCode::Char('w')));
            let form = app.wizard_form.as_mut().unwrap();
            assert_eq!(form.step_idx, 0);
            assert!(!form.review_step);
            form.select_step(form.schema.steps.len() - 1);
            app.advance_wizard_step();
            app.handle_key(key(KeyCode::Tab));
            assert!(app.wizard_form.as_ref().unwrap().review_step);
            app.handle_key(key(KeyCode::BackTab));
            assert!(!app.wizard_form.as_ref().unwrap().review_step);
            app.advance_wizard_step();
            app.handle_key(key(KeyCode::Esc));
            assert!(matches!(app.mode, Mode::Dashboard));
            assert_eq!(app.tab, tab);
            assert!(app.wizard_form.is_none());
        }
    }

    #[test]
    fn late_wizard_replies_do_not_change_a_new_session() {
        let mut app = dashboard();
        app.handle_key(key(KeyCode::Char('w')));
        let generation = app.wizard_generation;
        app.verifying = true;
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Char('w')));
        app.verifying = true;
        app.handle_msg(AppMsg::StepVerified {
            generation,
            result: Ok(VerifyStepResponse {
                step: "account".into(),
                ok: true,
                message: String::new(),
                field_errors: vec![],
            }),
        });
        app.handle_msg(AppMsg::SchemaLoaded {
            generation,
            for_wizard: true,
            replace_id: Some("old".into()),
            result: Ok(sample_schema(true)),
        });
        assert!(app.verifying);
        let form = app.wizard_form.unwrap();
        assert_eq!(form.step_idx, 0);
        assert!(form.replace_id.is_none());
    }

    #[test]
    fn wizard_escape_closes_edit_then_protects_unsaved_changes() {
        let mut app = dashboard();
        app.tab = Tab::Settings;
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Char('w')));
        assert!(matches!(app.mode, Mode::Dashboard));
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Char('w')));
        let form = app.wizard_form.as_mut().unwrap();
        form.answers
            .values
            .insert("username".into(), serde_json::json!("changed"));
        form.editing_text = true;
        app.handle_key(key(KeyCode::Esc));
        assert!(app.confirm_modal.is_none());
        app.handle_key(key(KeyCode::Esc));
        assert!(app.confirm_modal.is_some());
        app.handle_key(key(KeyCode::Esc));
        assert!(app.wizard_form.as_ref().unwrap().is_dirty());
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(app.mode, Mode::Dashboard));
    }

    #[tokio::test]
    async fn browser_only_accepts_web_urls() {
        assert!(open_browser("file:///tmp/untrusted").await.is_err());
        assert!(open_browser("not a url").await.is_err());
    }

    #[test]
    fn settings_arrows_and_tab_switch_panes_without_toggling_fields() {
        let mut app = App::new(
            47821,
            PathBuf::from("/tmp/config.toml"),
            sample_health(true),
            false,
            None,
            None,
        );
        app.tab = Tab::Settings;
        app.settings_form = Some(SchemaForm::from_schema(sample_schema(true), true, None));
        let vpn_idx = app
            .settings_form
            .as_ref()
            .unwrap()
            .schema
            .steps
            .iter()
            .position(|s| s.id == "vpn")
            .unwrap();
        app.settings_form.as_mut().unwrap().select_step(vpn_idx);
        let initial_vpn = app
            .settings_form
            .as_ref()
            .unwrap()
            .answers
            .get_bool("vpn_enabled");

        // Pressing Left moves focus to sidebar and MUST NOT toggle vpn_enabled
        app.handle_key(key(KeyCode::Left));
        assert!(app.settings_focus_sidebar);
        assert_eq!(
            app.settings_form
                .as_ref()
                .unwrap()
                .answers
                .get_bool("vpn_enabled"),
            initial_vpn
        );

        // Pressing Right moves focus back to fields and still does NOT toggle
        app.handle_key(key(KeyCode::Right));
        assert!(!app.settings_focus_sidebar);
        assert_eq!(
            app.settings_form
                .as_ref()
                .unwrap()
                .answers
                .get_bool("vpn_enabled"),
            initial_vpn
        );

        // Tab toggles sidebar <-> fields
        app.handle_key(key(KeyCode::Tab));
        assert!(app.settings_focus_sidebar);
        app.handle_key(key(KeyCode::Char('l')));
        assert!(!app.settings_focus_sidebar);

        // Space toggles the switch
        app.handle_key(key(KeyCode::Char(' ')));
        assert_ne!(
            app.settings_form
                .as_ref()
                .unwrap()
                .answers
                .get_bool("vpn_enabled"),
            initial_vpn
        );
    }

    #[test]
    fn sources_blocks_search_when_offline_and_tracks_dirty_separately() {
        let mut app = App::new(
            47821,
            PathBuf::from("/tmp/config.toml"),
            sample_health(true),
            false,
            None,
            None,
        );
        app.tab = Tab::Sources;
        app.sources.prowlarr_ready = false;

        // '/' must NOT enter search mode when Prowlarr is offline
        app.handle_key(key(KeyCode::Char('/')));
        assert!(!app.sources.searching);

        // Switching sub-tabs with Tab / Right still works while offline
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.sources.kind, SourcesKind::SubtitleProviders);
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.sources.kind, SourcesKind::Indexers);

        // Once online, dirty state is tracked per sub-tab
        app.sources.prowlarr_ready = true;
        app.sources.indexers.push(IndexerEntry {
            name: "YTS".into(),
            privacy: "public".into(),
            protocol: "torrent".into(),
            enabled: false,
            configured: false,
            id: None,
        });
        app.handle_key(key(KeyCode::Char(' ')));
        assert!(app.sources.dirty_indexers);
        assert!(!app.sources.dirty_providers);

        // Quitting with unsaved changes opens confirmation modal instead of quitting
        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        assert!(app.confirm_modal.is_some());
    }

    #[test]
    fn renders_all_tui_modes_and_tabs_cleanly_on_80x24_and_120x36() {
        for (w, h) in [(80, 24), (120, 36)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();

            // 1. Setup Wizard mode
            let mut app = App::new(
                47821,
                PathBuf::from("/home/u/.config/assemblrr/config.toml"),
                sample_health(false),
                false,
                None,
                None,
            );
            app.wizard_form = Some(SchemaForm::from_schema(sample_schema(false), false, None));
            terminal.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();

            // 2. Apply Progress mode
            app.mode = Mode::ApplyProgress(ApplyProgressState {
                phase: "wiring".into(),
                message: "Configuring Seerr…".into(),
                progress_percent: 82,
                services: BTreeMap::from([
                    (
                        "jellyfin".into(),
                        ("ready".into(), Some("Account & GPU ready".into())),
                    ),
                    (
                        "seerr".into(),
                        ("configuring".into(), Some("linking Radarr & Sonarr".into())),
                    ),
                ]),
                ..Default::default()
            });
            terminal.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();

            // 3. Dashboard tabs (Stack, Settings, Sources, Activity, Daemon)
            app.mode = Mode::Dashboard;
            app.stack_status = Some(StackStatusResponse {
                installed: true,
                docker_available: true,
                ready_count: 2,
                total_count: 2,
                services: vec![
                    ServiceStatus {
                        id: "jellyfin".into(),
                        name: "Jellyfin".into(),
                        state: "healthy".into(),
                        health: Some("healthy".into()),
                        ready: true,
                        ui_url: Some("http://127.0.0.1:8096".into()),
                        detail: None,
                    },
                    ServiceStatus {
                        id: "seerr".into(),
                        name: "Seerr".into(),
                        state: "healthy".into(),
                        health: Some("healthy".into()),
                        ready: true,
                        ui_url: Some("http://127.0.0.1:5055".into()),
                        detail: None,
                    },
                ],
                health_issues: vec![],
            });
            app.settings_form = Some(SchemaForm::from_schema(sample_schema(true), true, None));

            for tab in Tab::ALL {
                app.tab = tab;
                let screen = terminal.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
                let text: String = screen.buffer.content.iter().map(|c| c.symbol()).collect();
                let header: String = screen.buffer.content[w as usize..2 * w as usize]
                    .iter()
                    .map(|c| c.symbol())
                    .collect();
                let (tabs, shortcut) = header.split_once("w:Setup").unwrap();
                assert!(tabs.trim_end().ends_with("5:Daemon ◐"), "{header}");
                assert!(tabs.contains("4:Activity"));
                if w == 120 {
                    assert!(tabs.contains(concat!("v", env!("CARGO_PKG_VERSION"))));
                    assert_eq!(shortcut, " Wizard │");
                } else {
                    assert_eq!(shortcut, " │");
                }
                if tab == Tab::Stack {
                    assert!(text.contains(" Open ") && text.contains(" Logs ") && text.contains(" Quit"));
                }
            }

            // Logs overlay + Recovery modal + Help overlay
            app.tab = Tab::Stack;
            app.logs_view = Some(LogsViewState {
                service_id: "jellyfin".into(),
                service_name: "Jellyfin".into(),
                tail: 300,
                lines: vec![
                    "Status=running ExitCode=0".into(),
                    "--- container logs ---".into(),
                    "[INF] Server started".into(),
                    "[WRN] Slow indexer".into(),
                    "[ERR] Sample error".into(),
                ],
                scroll: 0,
                follow_bottom: true,
                last_max_scroll: Cell::new(0),
                loading: false,
                error: None,
            });
            terminal.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
            app.logs_view = None;

            app.setup_recovery = Some(SetupRecovery {
                id: "abc".into(),
                completed: vec!["qbittorrent".into()],
                remaining: vec!["seerr".into()],
            });
            app.show_recovery_modal = true;
            terminal.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
            app.show_recovery_modal = false;

            app.show_help = true;
            terminal.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
        }
    }

    #[test]
    fn ssh_tunnel_helper_collects_active_service_ports() {
        let mut app = App::new(
            47821,
            PathBuf::from("/tmp/config.toml"),
            sample_health(true),
            false,
            None,
            None,
        );
        app.stack_status = Some(StackStatusResponse {
            installed: true,
            docker_available: true,
            ready_count: 2,
            total_count: 2,
            services: vec![
                ServiceStatus {
                    id: "jellyfin".into(),
                    name: "Jellyfin".into(),
                    state: "healthy".into(),
                    health: None,
                    ready: true,
                    ui_url: Some("http://127.0.0.1:8096".into()),
                    detail: None,
                },
                ServiceStatus {
                    id: "seerr".into(),
                    name: "Seerr".into(),
                    state: "healthy".into(),
                    health: None,
                    ready: true,
                    ui_url: Some("http://127.0.0.1:5055".into()),
                    detail: None,
                },
            ],
            health_issues: vec![],
        });
        let cmd = crate::tui::ui::system::build_ssh_tunnel_command(&app);
        assert!(cmd.contains("-L 8096:127.0.0.1:8096"));
        assert!(cmd.contains("-L 5055:127.0.0.1:5055"));
    }

    fn buffer_rows(buf: &ratatui::buffer::Buffer) -> Vec<String> {
        let w = usize::from(buf.area.width);
        let h = usize::from(buf.area.height);
        (0..h)
            .map(|y| {
                buf.content[y * w..(y + 1) * w]
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
            })
            .collect()
    }

    fn realistic_11_service_stack() -> StackStatusResponse {
        StackStatusResponse {
            installed: true,
            docker_available: true,
            ready_count: 11,
            total_count: 11,
            services: vec![
                ("jellyfin", "Jellyfin", Some("http://127.0.0.1:8096")),
                ("seerr", "Seerr", Some("http://127.0.0.1:5055")),
                ("radarr", "Radarr", Some("http://127.0.0.1:7878")),
                ("sonarr", "Sonarr", Some("http://127.0.0.1:8989")),
                ("prowlarr", "Prowlarr", Some("http://127.0.0.1:9696")),
                ("bazarr", "Bazarr", Some("http://127.0.0.1:6768")),
                ("qbittorrent", "qBittorrent", Some("http://127.0.0.1:8081")),
                ("recyclarr", "Recyclarr", None),
                ("gluetun", "Gluetun (VPN)", None),
                ("deunhealth", "Deunhealth", None),
                ("byparr", "Byparr", None),
            ]
            .into_iter()
            .map(|(id, name, url)| ServiceStatus {
                id: id.into(),
                name: name.into(),
                state: "healthy".into(),
                health: Some("healthy".into()),
                ready: true,
                ui_url: url.map(ToOwned::to_owned),
                detail: None,
            })
            .collect(),
            health_issues: vec![assemblrr_protocol::StackHealthIssue {
                service: "radarr".into(),
                severity: "warning".into(),
                message: "New update is available: v7.1.2.11103".into(),
            }],
        }
    }

    #[test]
    fn renders_cleanly_on_small_60x29_and_narrow_44x18_terminals() {
        use assemblrr_protocol::ConnectedClient;

        let mut app = App::new(
            47821,
            PathBuf::from("/home/soulis/.config/assemblrr/config.toml"),
            HealthResponse {
                version: "2.0.0-alpha.1".into(),
                installed: true,
                docker_available: true,
                daemon_port: 47821,
                install_dir: Some("/home/soulis/naelu".into()),
                media_dir: Some("/home/soulis/naelu-media".into()),
            },
            false,
            None,
            None,
        );
        app.ws_connected = true;
        app.daemon_service_installed = true;
        app.stack_status = Some(realistic_11_service_stack());
        app.settings_form = Some(SchemaForm::from_schema(sample_schema(true), true, None));
        app.daemon_info = Some(DaemonInfoResponse {
            version: "2.0.0-alpha.1".into(),
            bind_addr: "0.0.0.0".into(),
            daemon_port: 47821,
            lan_addresses: vec!["192.168.1.15".into(), "100.64.0.12".into()],
            uptime_secs: 5420,
            clients: vec![
                ConnectedClient {
                    id: 1,
                    user: "Local Admin".into(),
                    role: "local_admin".into(),
                    client: "TUI".into(),
                    peer_ip: "127.0.0.1".into(),
                    is_local: true,
                    connected_secs: 120,
                    transport: "ws".into(),
                },
                ConnectedClient {
                    id: 2,
                    user: "soulis".into(),
                    role: "user".into(),
                    client: "Naelu Android".into(),
                    peer_ip: "192.168.1.42".into(),
                    is_local: false,
                    connected_secs: 45,
                    transport: "stream".into(),
                },
            ],
        });

        // 1. Exact small terminal size from screenshots: 60x29
        let dump = std::env::var_os("ASSEMBLRR_DUMP_TUI").is_some();
        let mut term = Terminal::new(TestBackend::new(60, 29)).unwrap();

        // Stack tab
        app.tab = Tab::Stack;
        let frame = term.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
        let rows = buffer_rows(frame.buffer);
        let screen = rows.join("\n");
        if dump {
            println!("=== STACK 60x29 ===\n{screen}\n");
        }
        let header_row = &rows[1];
        assert!(header_row.contains("4:Activity"), "header clipped: {header_row}");
        assert!(header_row.contains("5:Daemon"), "Daemon tab hidden: {header_row}");
        assert!(!header_row.contains("Activw:"), "header collided: {header_row}");
        assert!(screen.contains("qBittorrent"), "qBittorrent truncated:\n{screen}");
        assert!(screen.contains("Gluetun (VPN)"), "Gluetun truncated:\n{screen}");
        assert!(screen.contains("Deunhealth"), "Deunhealth truncated:\n{screen}");
        assert!(screen.contains("http://127.0.0.1:8096"), "URL mangled:\n{screen}");
        assert!(screen.contains("http://127.0.0.1:8081"), "qBit URL mangled:\n{screen}");
        let footer_row = rows.last().unwrap();
        assert!(footer_row.contains("Quit"), "Quit cut off in footer: {footer_row}");
        assert!(footer_row.contains("Help"), "Help cut off in footer: {footer_row}");

        // Daemon tab + connected clients + no wrapped mega -L one-liner
        app.tab = Tab::Daemon;
        let frame = term.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
        let rows = buffer_rows(frame.buffer);
        let screen = rows.join("\n");
        if dump {
            println!("=== DAEMON 60x29 ===\n{screen}\n");
        }
        assert!(screen.contains("0.0.0.0:47821"), "missing bind addr:\n{screen}");
        assert!(screen.contains("192.168.1.15:47821"), "missing LAN URL:\n{screen}");
        assert!(screen.contains("Connected Clients (2 · 1 remote)"), "missing clients header:\n{screen}");
        assert!(screen.contains("Local Admin") && screen.contains("TUI"), "missing local client:\n{screen}");
        assert!(screen.contains("soulis") && screen.contains("Naelu Android"), "missing remote client:\n{screen}");
        assert!(!screen.contains("-L 8096:127.0.0.1:8096"), "inline -L blob should be in modal:\n{screen}");

        // Press 't' -> SSH Tunnel modal opens cleanly; press 'c' -> copies one-liner
        app.handle_key(key(KeyCode::Char('t')));
        assert!(app.show_ssh_modal);
        let frame = term.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
        let modal_screen = buffer_rows(frame.buffer).join("\n");
        if dump {
            println!("=== SSH MODAL 60x29 ===\n{modal_screen}\n");
        }
        assert!(modal_screen.contains("SSH Port Forwarding"), "{modal_screen}");
        assert!(modal_screen.contains("-L 8096:127.0.0.1:8096 \\"), "{modal_screen}");
        app.handle_key(key(KeyCode::Char('c')));
        let copied = app.pending_clipboard.take().expect("should queue clipboard copy");
        assert!(copied.starts_with("ssh -L 8096:127.0.0.1:8096"));
        app.handle_key(key(KeyCode::Esc));
        assert!(!app.show_ssh_modal);

        // Settings tab at 60x29: values must actually be visible (not pushed off-screen!)
        app.tab = Tab::Settings;
        let frame = term.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
        let settings_screen = buffer_rows(frame.buffer).join("\n");
        if dump {
            println!("=== SETTINGS 60x29 ===\n{settings_screen}\n");
        }
        assert!(settings_screen.contains("Category"), "{settings_screen}");

        // Sources + Activity + Help at 60x29
        for tab in [Tab::Sources, Tab::Activity] {
            app.tab = tab;
            let frame = term.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
            if dump {
                println!("=== {:?} 60x29 ===\n{}\n", tab, buffer_rows(frame.buffer).join("\n"));
            }
        }
        app.show_help = true;
        let frame = term.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
        if dump {
            println!("=== HELP 60x29 ===\n{}\n", buffer_rows(frame.buffer).join("\n"));
        }
        app.show_help = false;

        // 2. Ultra-narrow 44x18 and too-small 30x10 must render cleanly without panics
        let mut narrow = Terminal::new(TestBackend::new(44, 18)).unwrap();
        for tab in Tab::ALL {
            app.tab = tab;
            let frame = narrow.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
            let rows = buffer_rows(frame.buffer);
            assert!(rows[1].contains(tab.label()), "active tab missing on 44x18: {}", rows[1]);
        }

        let mut tiny = Terminal::new(TestBackend::new(30, 10)).unwrap();
        let frame = tiny.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
        let tiny_screen = buffer_rows(frame.buffer).join("\n");
        assert!(tiny_screen.contains("Terminal too small"), "{tiny_screen}");
    }
}
