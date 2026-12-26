use std::collections::BTreeMap;
use std::path::PathBuf;

use assemblrr_protocol::{
    ApplySetupResponse, CancelRequestResponse, DownloadItem, DownloadsResponse, HealthResponse,
    IndexerEntry, IndexersResponse, PendingRequestsResponse, RetrySearchResponse,
    ServiceLogsResponse, SetupRecovery, SetupSchemaResponse, SetupStatus, StackActionResponse,
    StackStatusResponse, SubtitleProviderEntry, SubtitleProvidersResponse, TransferLimits,
    UpdateIndexersResponse, UpdateSubtitleProvidersResponse, VerifyStepResponse, WsEvent,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use crate::cli;
use crate::tui::api::{DaemonClient, WsConnectionEvent};
use crate::tui::form::{PickerKind, SchemaForm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Stack,
    Settings,
    Sources,
    Activity,
    System,
}

impl Tab {
    pub const ALL: [Tab; 5] = [
        Tab::Stack,
        Tab::Settings,
        Tab::Sources,
        Tab::Activity,
        Tab::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Stack => "Stack",
            Tab::Settings => "Settings",
            Tab::Sources => "Sources",
            Tab::Activity => "Activity",
            Tab::System => "System",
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
            message: "Submitting configuration to assemblrr daemon…".to_string(),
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
    pub query: String,
    pub cursor: usize,
    pub prowlarr_ready: bool,
    pub bazarr_ready: bool,
    pub indexers: Vec<IndexerEntry>,
    pub providers: Vec<SubtitleProviderEntry>,
    pub selected_indexers: Vec<String>,
    pub selected_providers: Vec<String>,
    pub dirty: bool,
    pub loaded_indexers: bool,
    pub loaded_providers: bool,
}

impl Default for SourcesState {
    fn default() -> Self {
        Self {
            kind: SourcesKind::Indexers,
            searching: false,
            query: String::new(),
            cursor: 0,
            prowlarr_ready: false,
            bazarr_ready: false,
            indexers: Vec::new(),
            providers: Vec::new(),
            selected_indexers: Vec::new(),
            selected_providers: Vec::new(),
            dirty: false,
            loaded_indexers: false,
            loaded_providers: false,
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
    pub dl_kib: String,
    pub ul_kib: String,
}

#[derive(Debug, Clone)]
pub struct ActivityState {
    pub pane: ActivityPane,
    pub downloads: Vec<DownloadItem>,
    pub requests: PendingRequestsResponse,
    pub limits: TransferLimits,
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
    SetupStatusLoaded(Result<SetupStatus, String>),
    SchemaLoaded {
        for_wizard: bool,
        replace_id: Option<String>,
        result: Result<SetupSchemaResponse, String>,
    },
    StepVerified {
        advance_after: bool,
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
    pub mode: Mode,
    pub tab: Tab,
    pub busy_label: Option<String>,
    pub toast: Option<Toast>,
    pub show_help: bool,
    pub confirm_modal: Option<ConfirmAction>,
    pub setup_recovery: Option<SetupRecovery>,
    pub show_recovery_modal: bool,
    pub setup_warnings: Vec<String>,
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
            mode,
            tab: Tab::Stack,
            busy_label: None,
            toast: None,
            show_help: false,
            confirm_modal: None,
            setup_recovery: None,
            show_recovery_modal: false,
            setup_warnings: Vec::new(),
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
    }

    pub fn show_toast(&mut self, message: impl Into<String>, level: ToastLevel) {
        self.toast = Some(Toast {
            message: message.into(),
            level,
            expires_at_tick: self.tick.saturating_add(45),
        });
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

    fn fetch_setup_status(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn(async move { AppMsg::SetupStatusLoaded(client.setup_status().await) });
    }

    fn fetch_schema(&self, for_wizard: bool, replace_id: Option<String>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.spawn(async move {
            let result = client.setup_schema_cli().await;
            AppMsg::SchemaLoaded {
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
        let Some(client) = self.client.clone() else {
            return;
        };
        self.busy_label = Some(format!("Running stack {action}…"));
        self.spawn(async move {
            let result = client.stack_action(action).await;
            AppMsg::StackActionDone {
                action: action.to_string(),
                result,
            }
        });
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
        self.busy_label = Some("Loading Prowlarr indexers…".to_string());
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
        self.busy_label = Some("Loading Bazarr providers…".to_string());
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
        let Some(form) = self.wizard_form.as_mut() else {
            return;
        };
        let Some(step) = form.current_step().cloned() else {
            return;
        };
        let answers = form.submission_answers();
        // Always run local client-side schema check first for instant feedback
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
            self.busy_label = Some(format!("Verifying {}…", step.title));
            let step_id = step.id.clone();
            self.spawn(async move {
                let result = client.verify_step(&step_id, answers).await;
                AppMsg::StepVerified {
                    advance_after: true,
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
        self.busy_label = Some("Starting configuration apply…".to_string());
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
        self.busy_label = Some("Resuming unfinished changes…".to_string());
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
            AppMsg::SetupStatusLoaded(Ok(st)) => {
                self.setup_recovery = st.pending.clone();
                if st.running {
                    if !matches!(self.mode, Mode::ApplyProgress(_)) {
                        self.mode = Mode::ApplyProgress(ApplyProgressState {
                            phase: "running".into(),
                            message: "Setup apply is currently in progress…".into(),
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
            AppMsg::SchemaLoaded {
                for_wizard,
                replace_id,
                result,
            } => {
                self.busy_label = None;
                match result {
                    Ok(schema) => {
                        if for_wizard {
                            self.wizard_form = Some(SchemaForm::from_schema(schema, false, replace_id));
                        } else {
                            self.settings_form = Some(SchemaForm::from_schema(schema, true, replace_id));
                        }
                    }
                    Err(e) => self.show_toast(format!("Failed to load schema: {e}"), ToastLevel::Error),
                }
            }
            AppMsg::StepVerified {
                advance_after,
                result,
            } => {
                self.busy_label = None;
                match result {
                    Ok(resp) => {
                        if resp.ok {
                            if advance_after {
                                self.advance_wizard_step();
                            }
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
                self.busy_label = None;
                match result {
                    Ok(resp) => {
                        if resp.accepted {
                            self.show_recovery_modal = false;
                            self.mode = Mode::ApplyProgress(ApplyProgressState {
                                message: resp.message,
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
                self.busy_label = None;
                match result {
                    Ok(res) => {
                        self.stack_status = Some(res.status);
                        self.show_toast(
                            format!("Stack {action} completed"),
                            ToastLevel::Info,
                        );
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
                                // Jump to bottom on fresh load
                                logs.scroll = logs.lines.len().saturating_sub(16) as u16;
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
                self.busy_label = None;
                match result {
                    Ok(resp) => {
                        self.sources.prowlarr_ready = resp.prowlarr_ready;
                        if sync_selected {
                            self.sources.selected_indexers = resp
                                .indexers
                                .iter()
                                .filter(|i| i.configured && i.enabled)
                                .map(|i| i.name.clone())
                                .collect();
                            self.sources.dirty = false;
                        }
                        self.sources.indexers = resp.indexers;
                        self.sources.loaded_indexers = true;
                        if !self.sources.indexers.is_empty() {
                            self.sources.cursor =
                                self.sources.cursor.min(self.sources.indexers.len() - 1);
                        } else {
                            self.sources.cursor = 0;
                        }
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::IndexersSaved(result) => {
                self.busy_label = None;
                match result {
                    Ok(resp) => {
                        self.sources.dirty = false;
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
                        let q = (!self.sources.query.trim().is_empty())
                            .then(|| self.sources.query.clone());
                        self.fetch_indexers(q, true);
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::ProvidersLoaded {
                sync_selected,
                result,
            } => {
                self.busy_label = None;
                match result {
                    Ok(resp) => {
                        self.sources.bazarr_ready = resp.bazarr_ready;
                        if sync_selected {
                            self.sources.selected_providers = resp
                                .providers
                                .iter()
                                .filter(|p| p.enabled)
                                .map(|p| p.name.clone())
                                .collect();
                            self.sources.dirty = false;
                        }
                        self.sources.providers = resp.providers;
                        self.sources.loaded_providers = true;
                        if !self.sources.providers.is_empty() {
                            self.sources.cursor =
                                self.sources.cursor.min(self.sources.providers.len() - 1);
                        } else {
                            self.sources.cursor = 0;
                        }
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::ProvidersSaved(result) => {
                self.busy_label = None;
                match result {
                    Ok(resp) => {
                        self.sources.dirty = false;
                        self.show_toast(
                            format!("Subtitle providers saved ({} enabled)", resp.enabled_count),
                            ToastLevel::Info,
                        );
                        let q = (!self.sources.query.trim().is_empty())
                            .then(|| self.sources.query.clone());
                        self.fetch_providers(q, true);
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::DownloadsLoaded(Ok(resp)) => {
                self.activity.downloads = resp.downloads;
            }
            AppMsg::DownloadsLoaded(Err(_)) => {}
            AppMsg::RequestsLoaded(Ok(resp)) => {
                self.activity.requests = resp;
            }
            AppMsg::RequestsLoaded(Err(_)) => {}
            AppMsg::LimitsLoaded(Ok(limits)) => {
                self.activity.limits = limits;
            }
            AppMsg::LimitsLoaded(Err(_)) => {}
            AppMsg::LimitsSaved(result) => {
                self.busy_label = None;
                match result {
                    Ok(limits) => {
                        self.activity.limits = limits;
                        self.show_toast("Transfer speed limits updated", ToastLevel::Info);
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::RequestRetried(result) => {
                self.busy_label = None;
                match result {
                    Ok(res) => {
                        self.show_toast(res.message, ToastLevel::Info);
                        self.fetch_activity();
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::RequestCancelled(result) => {
                self.busy_label = None;
                match result {
                    Ok(res) => {
                        self.show_toast(res.message, ToastLevel::Info);
                        self.fetch_activity();
                    }
                    Err(e) => self.show_toast(e, ToastLevel::Error),
                }
            }
            AppMsg::DaemonServiceChanged { installed, result } => {
                self.busy_label = None;
                match result {
                    Ok(()) => {
                        self.daemon_service_installed = installed;
                        self.show_toast(
                            if installed {
                                "Installed user auto-start daemon service"
                            } else {
                                "Removed user auto-start daemon service"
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
                        "Configuration applied and stack is ready.".into()
                    } else {
                        format!("Applied with {} warning(s).", warnings.len())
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
                self.fetch_schema(false, None);
            }
            WsEvent::SetupError { message } => {
                if let Mode::ApplyProgress(p) = &mut self.mode {
                    p.error = Some(message.clone());
                    p.message = "Setup apply failed.".into();
                }
                self.show_toast(message, ToastLevel::Error);
                self.fetch_setup_status();
            }
            WsEvent::StackHealth { services } => {
                let ready_count = services.iter().filter(|s| s.ready).count();
                let total_count = services.len();
                if let Some(st) = self.stack_status.as_mut() {
                    st.services = services;
                    st.ready_count = ready_count;
                    st.total_count = total_count;
                }
            }
            WsEvent::DownloadProgress { downloads } => {
                self.activity.downloads = downloads;
            }
            WsEvent::MediaReady { title, .. } => {
                self.show_toast(format!("Ready in Jellyfin: {title}"), ToastLevel::Info);
                if self.activity.loaded {
                    self.fetch_activity();
                }
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        // Always allow Ctrl+C to quit cleanly
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        // Help modal takes top priority
        if self.show_help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')) {
                self.show_help = false;
            }
            return;
        }

        // Confirmation modal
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

        // Interrupted changes recovery modal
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
                        self.mode = Mode::SetupWizard;
                        self.fetch_schema(true, id);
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

    fn execute_confirm(&mut self, kind: ConfirmKind) {
        match kind {
            ConfirmKind::StopStack => self.trigger_stack_action("stop"),
            ConfirmKind::CancelRequest { id } => {
                if let Some(client) = self.client.clone() {
                    self.busy_label = Some("Cancelling…".to_string());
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
        }
    }

    fn handle_progress_key(&mut self, key: KeyEvent) {
        let (done, has_error) = match &self.mode {
            Mode::ApplyProgress(p) => (p.done, p.error.is_some()),
            _ => return,
        };
        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Enter | KeyCode::Esc if done || has_error => {
                if self.health.as_ref().is_some_and(|h| h.installed) || done {
                    self.mode = Mode::Dashboard;
                    self.tab = Tab::Stack;
                    self.fetch_stack_status();
                } else {
                    self.mode = Mode::SetupWizard;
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
                    self.mode = Mode::SetupWizard;
                    self.fetch_schema(true, id);
                }
            }
            _ => {}
        }
    }

    fn handle_form_input(form: &mut SchemaForm, key: KeyEvent) -> bool {
        // Active modal picker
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

        // Active inline text editing
        if form.editing_text {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
                form.reveal_secret = !form.reveal_secret;
                return true;
            }
            match key.code {
                KeyCode::Enter => form.commit_text_edit(),
                KeyCode::Esc => form.cancel_text_edit(),
                KeyCode::Backspace => {
                    form.text_buf.pop();
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    form.text_buf.push(c);
                }
                _ => {}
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
            if form.review_step {
                match key.code {
                    KeyCode::Char('q') => self.should_quit = true,
                    KeyCode::Char('?') => self.show_help = true,
                    KeyCode::Enter => self.submit_form(true),
                    KeyCode::Char('p') | KeyCode::Backspace | KeyCode::Esc | KeyCode::Left => {
                        form.review_step = false;
                    }
                    _ => {}
                }
                return;
            }
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
            if let Some(form) = self.wizard_form.as_mut() {
                form.reveal_secret = !form.reveal_secret;
            }
            return;
        }

        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Esc => {
                if self.health.as_ref().is_some_and(|h| h.installed) {
                    self.mode = Mode::Dashboard;
                }
            }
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
            KeyCode::Left => {
                if let Some(f) = self.wizard_form.as_mut() {
                    f.cycle_select_inline(-1);
                }
            }
            KeyCode::Right => {
                if let Some(f) = self.wizard_form.as_mut() {
                    f.cycle_select_inline(1);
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
                        self.show_toast("No mounted disks detected on this step", ToastLevel::Warn);
                    }
                }
            }
            KeyCode::Char('n') | KeyCode::Tab => self.verify_and_advance_wizard(),
            KeyCode::Char('p') | KeyCode::BackTab => {
                if let Some(f) = self.wizard_form.as_mut() {
                    if f.step_idx > 0 {
                        f.select_step(f.step_idx - 1);
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_dashboard_key(&mut self, key: KeyEvent) {
        // Intercept modal/text input states inside active tabs BEFORE global shortcuts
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

        // Global Dashboard shortcuts
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                return;
            }
            KeyCode::Char('?') => {
                self.show_help = true;
                return;
            }
            KeyCode::Tab => {
                self.switch_tab(self.tab.next());
                return;
            }
            KeyCode::BackTab => {
                self.switch_tab(self.tab.prev());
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
                self.switch_tab(Tab::System);
                return;
            }
            _ => {}
        }

        match self.tab {
            Tab::Stack => self.handle_stack_key(key),
            Tab::Settings => self.handle_settings_key(key),
            Tab::Sources => self.handle_sources_key(key),
            Tab::Activity => self.handle_activity_key(key),
            Tab::System => self.handle_system_key(key),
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
                SourcesKind::Indexers if !self.sources.loaded_indexers => {
                    self.fetch_indexers(None, true);
                }
                SourcesKind::SubtitleProviders if !self.sources.loaded_providers => {
                    self.fetch_providers(None, true);
                }
                _ => {}
            },
            Tab::Activity => self.fetch_activity(),
            Tab::System => {
                self.daemon_service_installed = cli::daemon_service_installed();
                self.fetch_health();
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
            KeyCode::Enter | KeyCode::Char('l') => self.open_selected_service_logs(),
            KeyCode::Char('s') => self.trigger_stack_action("start"),
            KeyCode::Char('x') => {
                self.confirm_modal = Some(ConfirmAction {
                    title: "Stop Stack".into(),
                    prompt: "Stop all Docker Compose containers? (The daemon will stay running.)"
                        .into(),
                    kind: ConfirmKind::StopStack,
                });
            }
            KeyCode::Char('r') => self.trigger_stack_action("restart"),
            KeyCode::Char('R') => {
                self.fetch_stack_status();
                self.show_toast("Refreshing stack status…", ToastLevel::Info);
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
                logs.scroll = logs.scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                logs.scroll = logs.scroll.saturating_sub(1);
            }
            KeyCode::PageDown => {
                logs.scroll = logs.scroll.saturating_add(15);
            }
            KeyCode::PageUp => {
                logs.scroll = logs.scroll.saturating_sub(15);
            }
            KeyCode::Char('g') => logs.scroll = 0,
            KeyCode::Char('G') => {
                logs.scroll = logs.lines.len().saturating_sub(16) as u16;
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
            self.submit_form(false);
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
            if let Some(f) = self.settings_form.as_mut() {
                f.reveal_secret = !f.reveal_secret;
            }
            return;
        }

        match key.code {
            KeyCode::Char('[') => {
                if let Some(f) = self.settings_form.as_mut() {
                    let len = f.schema.steps.len();
                    if len > 0 {
                        f.select_step((f.step_idx + len - 1) % len);
                    }
                }
            }
            KeyCode::Char(']') => {
                if let Some(f) = self.settings_form.as_mut() {
                    let len = f.schema.steps.len();
                    if len > 0 {
                        f.select_step((f.step_idx + 1) % len);
                    }
                }
            }
            KeyCode::Char('h') => self.settings_focus_sidebar = true,
            KeyCode::Char('l') => self.settings_focus_sidebar = false,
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
            KeyCode::Left => {
                if !self.settings_focus_sidebar {
                    if let Some(f) = self.settings_form.as_mut() {
                        f.cycle_select_inline(-1);
                    }
                }
            }
            KeyCode::Right => {
                if self.settings_focus_sidebar {
                    self.settings_focus_sidebar = false;
                } else if let Some(f) = self.settings_form.as_mut() {
                    f.cycle_select_inline(1);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if self.settings_focus_sidebar {
                    self.settings_focus_sidebar = false;
                } else if let Some(f) = self.settings_form.as_mut() {
                    f.start_edit_selected();
                }
            }
            KeyCode::Char('d') => {
                if let Some(f) = self.settings_form.as_mut() {
                    let _ = f.open_disk_picker();
                }
            }
            KeyCode::Char('D') => {
                if self.settings_form.as_ref().is_some_and(SchemaForm::is_dirty) {
                    self.confirm_modal = Some(ConfirmAction {
                        title: "Discard Changes".into(),
                        prompt: "Revert all unsaved settings edits back to loaded values?".into(),
                        kind: ConfirmKind::DiscardSettings,
                    });
                }
            }
            KeyCode::Char('R') => {
                self.fetch_schema(false, None);
                self.show_toast("Reloaded settings schema", ToastLevel::Info);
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
                let q = (!self.sources.query.trim().is_empty())
                    .then(|| self.sources.query.clone());
                match self.sources.kind {
                    SourcesKind::Indexers => self.fetch_indexers(q, false),
                    SourcesKind::SubtitleProviders => self.fetch_providers(q, false),
                }
            }
            KeyCode::Backspace => {
                self.sources.query.pop();
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.sources.query.push(c);
            }
            _ => {}
        }
    }

    fn handle_sources_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            self.save_sources();
            return;
        }
        match key.code {
            KeyCode::Char('i') => {
                self.sources.kind = SourcesKind::Indexers;
                self.sources.cursor = 0;
                self.sources.query.clear();
                self.fetch_indexers(None, !self.sources.loaded_indexers);
            }
            KeyCode::Char('b') => {
                self.sources.kind = SourcesKind::SubtitleProviders;
                self.sources.cursor = 0;
                self.sources.query.clear();
                self.fetch_providers(None, !self.sources.loaded_providers);
            }
            KeyCode::Char('/') => {
                self.sources.searching = true;
            }
            KeyCode::Char('c') => {
                self.sources.query.clear();
                match self.sources.kind {
                    SourcesKind::Indexers => self.fetch_indexers(None, false),
                    SourcesKind::SubtitleProviders => self.fetch_providers(None, false),
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = self.sources_len();
                if len > 0 {
                    self.sources.cursor = (self.sources.cursor + 1) % len;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let len = self.sources_len();
                if len > 0 {
                    self.sources.cursor = (self.sources.cursor + len - 1) % len;
                }
            }
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle_current_source(),
            KeyCode::Char('R') => {
                let q = (!self.sources.query.trim().is_empty())
                    .then(|| self.sources.query.clone());
                match self.sources.kind {
                    SourcesKind::Indexers => self.fetch_indexers(q, true),
                    SourcesKind::SubtitleProviders => self.fetch_providers(q, true),
                }
            }
            _ => {}
        }
    }

    fn sources_len(&self) -> usize {
        match self.sources.kind {
            SourcesKind::Indexers => self.sources.indexers.len(),
            SourcesKind::SubtitleProviders => self.sources.providers.len(),
        }
    }

    fn toggle_current_source(&mut self) {
        match self.sources.kind {
            SourcesKind::Indexers => {
                let Some(entry) = self.sources.indexers.get(self.sources.cursor) else {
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
                self.sources.dirty = true;
            }
            SourcesKind::SubtitleProviders => {
                let Some(entry) = self.sources.providers.get(self.sources.cursor) else {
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
                self.sources.dirty = true;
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
                self.busy_label = Some("Syncing Prowlarr indexers…".to_string());
                self.spawn(async move {
                    AppMsg::IndexersSaved(client.update_indexers(selected).await)
                });
            }
            SourcesKind::SubtitleProviders => {
                let selected = self.sources.selected_providers.clone();
                self.busy_label = Some("Saving Bazarr subtitle providers…".to_string());
                self.spawn(async move {
                    AppMsg::ProvidersSaved(client.update_subtitle_providers(selected).await)
                });
            }
        }
    }

    fn handle_activity_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('f') => {
                self.activity.pane = match self.activity.pane {
                    ActivityPane::Downloads => ActivityPane::Requests,
                    ActivityPane::Requests => ActivityPane::Downloads,
                };
            }
            KeyCode::Char('L') => {
                self.activity.limits_modal = Some(LimitsModalState {
                    focus: 0,
                    dl_kib: (self.activity.limits.download_bytes_per_sec / 1024).to_string(),
                    ul_kib: (self.activity.limits.upload_bytes_per_sec / 1024).to_string(),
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
                        self.busy_label = Some(format!("Retrying search for {}…", req.title));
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
                            prompt: format!("Cancel and remove '{}' from download queue?", dl.title),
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
                                "Stop monitoring '{}' (existing files are preserved)?",
                                req.title
                            ),
                            kind: ConfirmKind::CancelRequest {
                                id: req.request_id.clone(),
                            },
                        });
                    }
                }
            },
            KeyCode::Char('R') => {
                self.fetch_activity();
                self.show_toast("Refreshed downloads & requests", ToastLevel::Info);
            }
            _ => {}
        }
    }

    fn handle_limits_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.activity.limits_modal.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.activity.limits_modal = None,
            KeyCode::Tab | KeyCode::Down | KeyCode::Up => {
                modal.focus = 1 - modal.focus;
            }
            KeyCode::Backspace => {
                if modal.focus == 0 {
                    modal.dl_kib.pop();
                } else {
                    modal.ul_kib.pop();
                }
            }
            KeyCode::Char(c) if c.is_ascii_digit() => {
                if modal.focus == 0 {
                    modal.dl_kib.push(c);
                } else {
                    modal.ul_kib.push(c);
                }
            }
            KeyCode::Enter => {
                let dl_kib = modal.dl_kib.trim().parse::<u64>().unwrap_or(0);
                let ul_kib = modal.ul_kib.trim().parse::<u64>().unwrap_or(0);
                self.activity.limits_modal = None;
                if let Some(client) = self.client.clone() {
                    self.busy_label = Some("Saving speed limits…".to_string());
                    let limits = TransferLimits {
                        download_bytes_per_sec: dl_kib.saturating_mul(1024),
                        upload_bytes_per_sec: ul_kib.saturating_mul(1024),
                    };
                    self.spawn(async move {
                        AppMsg::LimitsSaved(client.set_transfer_limits(limits).await)
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_system_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('i') => {
                self.busy_label = Some("Installing user daemon service…".to_string());
                self.spawn(async move {
                    AppMsg::DaemonServiceChanged {
                        installed: true,
                        result: cli::cmd_daemon_install().await,
                    }
                });
            }
            KeyCode::Char('u') => {
                let port = self.port;
                let state_dir = self
                    .client
                    .as_ref()
                    .map(|c| c.state_dir().clone())
                    .unwrap_or_else(assemblrr_core::config::Config::default_state_dir);
                self.busy_label = Some("Removing user daemon service…".to_string());
                self.spawn(async move {
                    AppMsg::DaemonServiceChanged {
                        installed: false,
                        result: cli::cmd_daemon_uninstall(port, &state_dir).await,
                    }
                });
            }
            KeyCode::Char('w') => {
                self.mode = Mode::SetupWizard;
                self.fetch_schema(true, None);
            }
            KeyCode::Char('R') => {
                self.daemon_service_installed = cli::daemon_service_installed();
                self.fetch_health();
                self.fetch_stack_status();
            }
            _ => {}
        }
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
            install_dir: Some("/srv/assemblrr".into()),
            media_dir: Some("/srv/media".into()),
        }
    }

    fn sample_cli_schema(installed: bool) -> SetupSchemaResponse {
        let mut s = build_setup_schema(
            PreflightReport {
                docker_available: true,
                docker_compose_available: true,
                detected_gpu: "intel".into(),
                disks: vec![],
                timezone: "UTC".into(),
                default_install_dir: "/srv/assemblrr".into(),
                default_media_dir: "/srv/media".into(),
            },
            None,
            true,
        );
        s.installed = installed;
        s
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
            app.wizard_form = Some(SchemaForm::from_schema(sample_cli_schema(false), false, None));
            terminal.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();

            // 2. Apply Progress mode
            app.mode = Mode::ApplyProgress(ApplyProgressState {
                phase: "wiring".into(),
                message: "Configuring Seerr…".into(),
                progress_percent: 82,
                services: BTreeMap::from([
                    ("jellyfin".into(), ("ready".into(), Some("Account & GPU ready".into()))),
                    ("seerr".into(), ("configuring".into(), Some("linking Radarr & Sonarr".into()))),
                ]),
                ..Default::default()
            });
            terminal.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();

            // 3. Dashboard tabs (Stack, Logs, Settings, Sources, Activity, System)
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
            app.settings_form = Some(SchemaForm::from_schema(sample_cli_schema(true), true, None));

            for tab in Tab::ALL {
                app.tab = tab;
                terminal.draw(|f| crate::tui::ui::draw(f, &app)).unwrap();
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
}
