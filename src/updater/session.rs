use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use super::{DownloadProgress, ReleaseInfo, StagedInfo, StagedUpdate, UpdateState};
use crate::config::{self, UpdatePolicy, UpdateSettings};
use crate::diagnostics::{self, Category};

const FIRST_CHECK: Duration = Duration::from_secs(6);
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 3600);
const STARTUP_COOLDOWN: Duration = Duration::from_secs(15 * 60);
pub(crate) const LOCAL_UPDATE_PAUSED: &str = "更新已暂停。请先结束仅本机，再检查、下载或安装更新。";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum InstallIntent {
    Exit,
    Restart,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Feedback {
    Silent,
    Manual,
    NewVersion,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Request {
    Check,
    Download(String),
    Cancel,
    Skip(String),
    Install { tag: String, intent: InstallIntent },
}

impl Request {
    pub(crate) fn allowed_locally(&self) -> bool {
        matches!(self, Self::Cancel | Self::Skip(_))
    }
}

pub(crate) enum Event {
    Checked {
        seq: u64,
        result: Result<Option<ReleaseInfo>, String>,
    },
    Progress {
        seq: u64,
        progress: DownloadProgress,
    },
    Staged {
        seq: u64,
        result: Result<StagedUpdate, String>,
    },
    Installed {
        info: ReleaseInfo,
        result: Result<(), String>,
    },
}

#[derive(Serialize, Deserialize)]
struct Record {
    checked_at: SystemTime,
    failures: u32,
    prerelease: bool,
    #[serde(default)]
    app_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    available_tag: Option<String>,
}

impl Record {
    fn reusable_at_startup(&self, settings: &UpdateSettings, now: SystemTime) -> bool {
        if self.prerelease != settings.include_prerelease
            || self.app_version != super::current_version()
        {
            return false;
        }
        if self.failures > 0 {
            return !self.remaining(now).is_zero();
        }
        self.available_tag
            .as_ref()
            .is_none_or(|tag| tag == &settings.skipped_version)
            && now
                .duration_since(self.checked_at)
                .is_ok_and(|age| age < STARTUP_COOLDOWN)
    }

    fn remaining(&self, now: SystemTime) -> Duration {
        let Ok(elapsed) = now.duration_since(self.checked_at) else {
            return Duration::ZERO;
        };
        let interval = match self.failures {
            0 => CHECK_INTERVAL,
            1 => Duration::from_secs(120),
            2 => Duration::from_secs(600),
            _ => Duration::from_secs(1800),
        };
        interval.saturating_sub(elapsed)
    }

    fn read(path: &Path) -> Result<Option<Self>, String> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        crate::atomic_file::write_bytes(path, &bytes, "check", "更新检查记录")
    }
}

pub(crate) struct Session {
    settings: UpdateSettings,
    path: PathBuf,
    record: Option<Record>,
    not_before: Instant,
    seq: u64,
    manual: bool,
    notified_tag: Option<String>,
    network_paused: bool,
    resume_download: bool,
    cancel: Option<oneshot::Sender<()>>,
    staged: Option<(String, StagedUpdate)>,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
}

fn clock_error(error: String) {
    diagnostics::warn(
        Category::Updater,
        "check_clock_failed",
        serde_json::json!({"error": error}),
    );
}

fn record_path() -> PathBuf {
    config::data_dir().join("updates").join("check.json")
}

pub(crate) fn install_on_exit(
    settings: &UpdateSettings,
    state: &UpdateState,
    local_only: bool,
) -> Option<Request> {
    if !local_only
        && let UpdateState::ReadyToRestart { info, staged } = state
        && settings.auto_installs(&info.tag)
        && !staged.needs_elevation
    {
        return Some(Request::Install {
            tag: info.tag.clone(),
            intent: InstallIntent::Exit,
        });
    }
    None
}

impl Session {
    #[cfg(test)]
    pub(crate) fn expire_for_test(&mut self) {
        self.settings.auto_check = true;
        self.record = None;
        self.not_before = Instant::now();
    }

    pub fn new(settings: &UpdateSettings, emit: impl Fn(Event) + Send + Sync + 'static) -> Self {
        let path = record_path();
        let record = if settings.auto_check {
            Record::read(&path)
                .unwrap_or_else(|error| {
                    clock_error(error);
                    None
                })
                .filter(|last| last.reusable_at_startup(settings, SystemTime::now()))
        } else {
            None
        };
        Self {
            settings: settings.clone(),
            path,
            record,
            not_before: Instant::now() + FIRST_CHECK,
            seq: 0,
            manual: false,
            notified_tag: None,
            network_paused: false,
            resume_download: false,
            cancel: None,
            staged: None,
            emit: Arc::new(emit),
        }
    }

    pub fn initial_state(&self) -> UpdateState {
        let Some(last) = &self.record else {
            return UpdateState::Idle;
        };
        if last.failures > 0 {
            return UpdateState::Failed {
                message: "上次检查更新失败，稍后将自动重试。".into(),
                info: None,
                staged: None,
            };
        }
        if let Some(tag) = &last.available_tag {
            return UpdateState::Skipped { tag: tag.clone() };
        }
        UpdateState::UpToDate {
            checked_at: last.checked_at,
        }
    }

    pub fn pause_network(&mut self, state: &mut UpdateState, paused: bool) -> bool {
        if paused == self.network_paused {
            return false;
        }
        self.network_paused = paused;
        if !paused {
            return std::mem::take(&mut self.resume_download) && self.auto_download(state);
        }
        if !matches!(
            state,
            UpdateState::Checking | UpdateState::Downloading { .. }
        ) {
            return false;
        }
        self.resume_download = !self.manual && matches!(state, UpdateState::Downloading { .. });
        self.abort();
        *state = state
            .available_info()
            .cloned()
            .map_or(UpdateState::Idle, UpdateState::Available);
        true
    }

    pub fn delay(&self, state: &UpdateState) -> Option<Duration> {
        if self.network_paused || !self.settings.auto_check || !state.can_auto_check() {
            return None;
        }
        let remaining = self
            .record
            .as_ref()
            .map_or(Duration::ZERO, |last| last.remaining(SystemTime::now()));
        Some(
            remaining
                .max(self.not_before.saturating_duration_since(Instant::now()))
                .min(Duration::from_secs(300)),
        )
    }

    pub fn tick(&mut self, state: &mut UpdateState) -> bool {
        if self.delay(state) != Some(Duration::ZERO) {
            return false;
        }
        self.start(state, None, false);
        true
    }

    pub fn reconfigure(&mut self, state: &mut UpdateState, settings: &UpdateSettings) -> bool {
        let path = record_path();
        if path != self.path {
            self.path = path;
            if let Some(last) = &self.record
                && let Err(error) = last.save(&self.path)
            {
                clock_error(error);
            }
        }
        let previous = std::mem::replace(&mut self.settings, settings.clone());
        let source_changed = settings.include_prerelease != previous.include_prerelease;
        let retry_source = settings.mirror != previous.mirror
            && matches!(state, UpdateState::Failed { info: None, .. });
        if source_changed || retry_source || (settings.auto_check && !previous.auto_check) {
            self.record = None;
            self.not_before = Instant::now() + Duration::from_secs(2);
        }
        if state.blocks_work() {
            return false;
        }
        if source_changed
            && (matches!(
                state,
                UpdateState::Checking | UpdateState::UpToDate { .. } | UpdateState::Skipped { .. }
            ) || state
                .available_info()
                .is_some_and(|info| info.prerelease && !settings.include_prerelease))
        {
            self.abort();
            self.staged = None;
            *state = UpdateState::Idle;
            return true;
        }
        if !self.manual
            && (!settings.auto_check && matches!(state, UpdateState::Checking)
                || settings.policy() != UpdatePolicy::InstallOnExit
                    && matches!(state, UpdateState::Downloading { .. }))
        {
            self.abort();
            *state = state
                .available_info()
                .cloned()
                .map_or(UpdateState::Idle, UpdateState::Available);
            return true;
        }
        previous.policy() != settings.policy() && self.auto_download(state)
    }

    fn auto_download(&mut self, state: &mut UpdateState) -> bool {
        if let UpdateState::Available(info) = state
            && self.settings.auto_installs(&info.tag)
            && info.asset_url.is_some()
        {
            if self.network_paused {
                self.resume_download = true;
                return false;
            }
            let info = info.clone();
            self.start(state, Some(info), false);
            return true;
        }
        false
    }

    pub fn request(&mut self, state: &mut UpdateState, request: Request) -> Result<bool, String> {
        if self.network_paused && !request.allowed_locally() {
            return Err(LOCAL_UPDATE_PAUSED.into());
        }
        match request {
            Request::Check if state.can_auto_check() => self.start(state, None, true),
            Request::Download(tag) if !state.is_busy() => {
                let info = state
                    .available_info()
                    .filter(|info| info.tag == tag && info.asset_url.is_some())
                    .ok_or("待下载版本已变化，请重新检查更新。")?
                    .clone();
                self.start(state, Some(info), true);
            }
            Request::Cancel if matches!(state, UpdateState::Downloading { .. }) => {
                self.abort();
                if let UpdateState::Downloading { info, .. } = std::mem::take(state) {
                    *state = UpdateState::Available(info);
                }
            }
            Request::Skip(tag)
                if !state.is_busy()
                    && state.available_info().is_some_and(|info| info.tag == tag) =>
            {
                self.staged = None;
                *state = UpdateState::Skipped { tag };
            }
            Request::Install { tag, intent } => self.install(state, &tag, intent)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn abort(&mut self) {
        self.seq = self.seq.wrapping_add(1);
        self.cancel = None;
    }

    fn start(&mut self, state: &mut UpdateState, download: Option<ReleaseInfo>, manual: bool) {
        self.abort();
        self.staged = None;
        let seq = self.seq;
        let emit = self.emit.clone();
        let settings = self.settings.clone();
        self.manual = manual;
        *state = match &download {
            Some(info) => UpdateState::Downloading {
                info: info.clone(),
                progress: DownloadProgress::initial(info.asset_size),
            },
            None => UpdateState::Checking,
        };
        let (cancel, stop) = oneshot::channel();
        self.cancel = Some(cancel);
        let downloading = download.is_some();
        let failed = move |error: String| {
            if downloading {
                Event::Staged {
                    seq,
                    result: Err(error),
                }
            } else {
                Event::Checked {
                    seq,
                    result: Err(error),
                }
            }
        };
        let spawn = std::thread::Builder::new()
            .name("update".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => return emit(failed(format!("无法启动更新服务：{error}"))),
                };
                let work = async {
                    if let Some(info) = download {
                        let result =
                            super::download_and_stage(&info, &settings.mirror, |progress| {
                                emit(Event::Progress { seq, progress });
                            })
                            .await;
                        Event::Staged { seq, result }
                    } else {
                        let result =
                            super::check_for_updates(settings.include_prerelease, &settings.mirror)
                                .await;
                        Event::Checked { seq, result }
                    }
                };
                runtime.block_on(async {
                    tokio::select! {
                        biased;
                        _ = stop => (),
                        event = work => emit(event),
                    }
                });
            });
        if let Err(error) = spawn {
            (self.emit)(failed(format!("无法创建更新线程：{error}")));
        }
    }

    pub fn manual(&self) -> bool {
        self.manual
    }

    pub fn acknowledge_notice(&mut self, tag: String) {
        self.notified_tag = Some(tag);
    }

    pub fn feedback(&self, state: &UpdateState, manual: bool) -> Feedback {
        if manual {
            return Feedback::Manual;
        }
        if let UpdateState::Available(info) = state
            && !self.network_paused
            && self.settings.policy() == UpdatePolicy::Notify
            && self.settings.skipped_version != info.tag
            && self.notified_tag.as_ref() != Some(&info.tag)
        {
            Feedback::NewVersion
        } else {
            Feedback::Silent
        }
    }

    pub fn accept(&mut self, state: &mut UpdateState, event: Event) -> bool {
        match event {
            Event::Checked { seq, result }
                if seq == self.seq && matches!(state, UpdateState::Checking) =>
            {
                self.cancel = None;
                let checked_at = SystemTime::now();
                let failures = if result.is_err() {
                    self.record
                        .as_ref()
                        .map_or(1, |last| last.failures.saturating_add(1))
                } else {
                    0
                };
                let last = Record {
                    checked_at,
                    failures,
                    prerelease: self.settings.include_prerelease,
                    app_version: super::current_version().to_owned(),
                    available_tag: result
                        .as_ref()
                        .ok()
                        .and_then(|info| info.as_ref())
                        .map(|info| info.tag.clone()),
                };
                if let Err(error) = last.save(&self.path) {
                    clock_error(error);
                }
                self.record = Some(last);
                *state = match result {
                    Ok(Some(info)) if self.manual || info.tag != self.settings.skipped_version => {
                        UpdateState::Available(info)
                    }
                    Ok(Some(info)) => UpdateState::Skipped { tag: info.tag },
                    Ok(None) => UpdateState::UpToDate { checked_at },
                    Err(message) => UpdateState::Failed {
                        message,
                        info: None,
                        staged: None,
                    },
                };
                self.auto_download(state);
            }
            Event::Progress { seq, progress } if seq == self.seq => {
                let UpdateState::Downloading {
                    progress: current, ..
                } = state
                else {
                    return false;
                };
                *current = progress;
            }
            Event::Staged { seq, result }
                if seq == self.seq && matches!(state, UpdateState::Downloading { .. }) =>
            {
                self.cancel = None;
                let UpdateState::Downloading { info, .. } = std::mem::take(state) else {
                    unreachable!()
                };
                match result {
                    Ok(payload) => {
                        let staged = StagedInfo {
                            needs_elevation: payload.needs_elevation,
                        };
                        self.staged = Some((info.tag.clone(), payload));
                        *state = UpdateState::ReadyToRestart { info, staged };
                    }
                    Err(message) => {
                        *state = UpdateState::Failed {
                            message,
                            info: Some(info),
                            staged: None,
                        }
                    }
                }
            }
            Event::Installed { info, result } if matches!(state, UpdateState::Installing) => {
                *state = match result {
                    Ok(()) => UpdateState::Restarting,
                    Err(mut message) => {
                        if let Err(error) = crate::platform::handoff_instance(false) {
                            message.push_str(&format!("；{error}"));
                        }
                        diagnostics::error(
                            Category::Updater,
                            "install_failed",
                            serde_json::json!({"tag": info.tag, "error": message}),
                        );
                        let staged = self.staged.as_ref().map(|(_, staged)| StagedInfo {
                            needs_elevation: staged.needs_elevation,
                        });
                        UpdateState::Failed {
                            message,
                            info: Some(info),
                            staged,
                        }
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn install(
        &mut self,
        state: &mut UpdateState,
        tag: &str,
        intent: InstallIntent,
    ) -> Result<(), String> {
        if state.is_busy()
            || intent == InstallIntent::Exit
                && install_on_exit(&self.settings, state, self.network_paused).is_none()
        {
            return Err("当前不能安装更新，请确认更新策略与下载状态。".into());
        }
        let info = state
            .available_info()
            .filter(|info| info.tag == tag)
            .ok_or("版本已变化，请重新检查。")?
            .clone();
        let (_, staged) = self
            .staged
            .as_ref()
            .filter(|(stored, _)| stored == tag)
            .ok_or("暂存更新不可用，请重新下载。")?;
        let payload = staged.clone();
        let emit = self.emit.clone();
        crate::platform::handoff_instance(true)?;
        if let Err(error) = std::thread::Builder::new()
            .name("install".into())
            .spawn(move || {
                let result = super::apply_staged(&payload, &info, intent);
                emit(Event::Installed { info, result });
            })
        {
            crate::platform::handoff_instance(false)?;
            return Err(format!("无法创建安装线程：{error}"));
        }
        self.manual = true;
        *state = UpdateState::Installing;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_session_suspends_automatic_and_manual_updates_and_rejects_late_results() {
        crate::config::isolate_data_dir();
        let mut session = Session::new(&UpdateSettings::default(), |_| panic!("unexpected event"));
        session.expire_for_test();
        let seq = session.seq;
        let mut state = UpdateState::Checking;
        assert!(session.pause_network(&mut state, true));
        assert!(!session.tick(&mut state));
        assert!(session.delay(&state).is_none());
        assert!(session.request(&mut state, Request::Check).is_err());
        assert!(!session.accept(
            &mut state,
            Event::Checked {
                seq,
                result: Ok(None)
            }
        ));
        assert!(matches!(state, UpdateState::Idle));
        assert!(!session.pause_network(&mut state, false));
        assert_eq!(session.delay(&state), Some(Duration::ZERO));
    }

    #[test]
    fn local_session_rejects_install_requests_before_payload_or_elevation() {
        config::isolate_data_dir();
        let mut settings = UpdateSettings::default();
        settings.set_policy(UpdatePolicy::InstallOnExit);
        let mut session = Session::new(&settings, |_| panic!("unexpected update task"));
        let info = crate::updater::parse_release_json(&serde_json::json!({
            "tag_name": "v99.0.0",
            "assets": [{"name":"glosyn.exe","browser_download_url":"invalid://local-test"}]
        }))
        .unwrap();
        for needs_elevation in [true, false] {
            let mut state = UpdateState::ReadyToRestart {
                info: info.clone(),
                staged: StagedInfo { needs_elevation },
            };
            let saved = state.clone();
            let mut payload = StagedUpdate::invalid_for_test();
            payload.needs_elevation = needs_elevation;
            session.staged = Some((info.tag.clone(), payload));
            session.pause_network(&mut state, true);
            let seq = session.seq;
            for intent in [
                InstallIntent::Restart,
                InstallIntent::Settings,
                InstallIntent::Exit,
            ] {
                let request = Request::Install {
                    tag: info.tag.clone(),
                    intent,
                };
                let error = session.request(&mut state, request).unwrap_err();
                assert!(error.contains("仅本机"), "{error}");
                assert_eq!(state, saved);
                assert_eq!(session.seq, seq);
            }
            assert!(install_on_exit(&settings, &state, true).is_none());
            assert!(!session.pause_network(&mut state, false));
            assert_eq!(state, saved);
            assert_eq!(
                install_on_exit(&settings, &state, false).is_some(),
                !needs_elevation
            );
            assert_eq!(session.staged.take().unwrap().0, info.tag);
            let request = Request::Install {
                tag: info.tag.clone(),
                intent: InstallIntent::Restart,
            };
            assert!(
                session
                    .request(&mut state, request)
                    .unwrap_err()
                    .contains("暂存")
            );
        }
    }

    #[test]
    fn local_session_resumes_only_permitted_automatic_downloads() {
        config::isolate_data_dir();
        let mut info = crate::updater::parse_release_json(&serde_json::json!({
            "tag_name": "v99.0.0",
            "assets": [{"name": "glosyn.exe", "browser_download_url": "invalid://local-test"}]
        }))
        .unwrap();
        info.inline_asset_sha256 = Some("0".repeat(64));
        for (manual, policy, skipped, resume) in [
            (false, UpdatePolicy::InstallOnExit, false, true),
            (true, UpdatePolicy::InstallOnExit, false, false),
            (false, UpdatePolicy::Notify, false, false),
            (false, UpdatePolicy::Manual, false, false),
            (false, UpdatePolicy::InstallOnExit, true, false),
        ] {
            let mut settings = UpdateSettings {
                mirror: config::UPDATE_MIRROR_DIRECT.to_owned(),
                ..UpdateSettings::default()
            };
            settings.set_policy(UpdatePolicy::InstallOnExit);
            let mut session = Session::new(&settings, |_| {});
            session.manual = manual;
            let mut state = UpdateState::Downloading {
                info: info.clone(),
                progress: DownloadProgress::initial(None),
            };
            let seq = session.seq;
            assert!(session.pause_network(&mut state, true));
            assert_eq!(state, UpdateState::Available(info.clone()));
            assert!(
                session
                    .request(&mut state, Request::Download(info.tag.clone()))
                    .is_err()
            );
            settings.set_policy(policy);
            if skipped {
                settings.skipped_version.clone_from(&info.tag);
            }
            assert!(!session.reconfigure(&mut state, &settings));
            assert_eq!(session.pause_network(&mut state, false), resume);
            assert_eq!(matches!(state, UpdateState::Downloading { .. }), resume);
            assert!(!session.pause_network(&mut state, false));
            assert!(!session.accept(
                &mut state,
                Event::Staged {
                    seq,
                    result: Err("过期下载".into())
                }
            ));
            assert_eq!(
                session.request(&mut state, Request::Cancel).unwrap(),
                resume
            );
            assert_eq!(state, UpdateState::Available(info.clone()));
        }
    }

    #[test]
    fn update_clock_handles_sleep_clock_reversal_and_capped_backoff() {
        let checked_at = SystemTime::UNIX_EPOCH + CHECK_INTERVAL;
        for (failures, seconds) in [
            (0, 14_400),
            (1, 120),
            (2, 600),
            (3, 1_800),
            (u32::MAX, 1_800),
        ] {
            let last = Record {
                checked_at,
                failures,
                prerelease: false,
                app_version: super::super::current_version().to_owned(),
                available_tag: None,
            };
            assert_eq!(last.remaining(checked_at), Duration::from_secs(seconds));
            assert_eq!(
                last.remaining(checked_at + Duration::from_secs(1)),
                Duration::from_secs(seconds - 1)
            );
            assert_eq!(
                last.remaining(checked_at - Duration::from_secs(1)),
                Duration::ZERO
            );
            assert_eq!(last.remaining(checked_at + CHECK_INTERVAL), Duration::ZERO);
        }
    }

    #[test]
    fn update_clock_retains_checks_and_backoff_but_not_download_authority() {
        config::isolate_data_dir();
        let mut settings = UpdateSettings::default();
        let mut state = UpdateState::Idle;
        let mut session = Session::new(&settings, |_| panic!());
        assert_eq!(session.delay(&state), None);
        assert!(!session.tick(&mut state));
        settings.set_policy(UpdatePolicy::Notify);
        session.reconfigure(&mut state, &settings);
        assert!(session.delay(&state).unwrap() <= Duration::from_secs(2));
        for failures in [1, 2, 3, 0] {
            state = UpdateState::Checking;
            let result = if failures == 0 {
                Ok(None)
            } else {
                Err("offline".into())
            };
            assert!(session.accept(&mut state, Event::Checked { seq: 0, result }));
            session = Session::new(&settings, |_| panic!());
            let last = session.record.as_ref().unwrap();
            assert_eq!(last.failures, failures);
            assert!(last.remaining(SystemTime::now()).as_secs() > 100);
            assert!(!session.tick(&mut state));
            assert!(session.staged.is_none());
            assert!(
                session
                    .request(&mut state, Request::Download("v99.0.0".into()))
                    .is_err()
            );
        }
        settings.include_prerelease = true;
        let changed = Session::new(&settings, |_| panic!());
        assert!(changed.record.is_none());
        assert!(changed.delay(&state).unwrap() <= FIRST_CHECK);
    }

    #[test]
    fn restart_rechecks_a_pending_update_without_trusting_cached_assets() {
        config::isolate_data_dir();
        let mut settings = UpdateSettings::default();
        settings.set_policy(UpdatePolicy::Notify);
        let mut session = Session::new(&settings, |_| panic!("unexpected update task"));
        let mut state = UpdateState::Checking;
        let info = super::super::parse_release_json(&serde_json::json!({
            "tag_name": "v99.0.0",
            "assets": [{"name":"glosyn.exe","browser_download_url":"invalid://local-test"}]
        }))
        .unwrap();
        assert!(session.accept(
            &mut state,
            Event::Checked {
                seq: 0,
                result: Ok(Some(info)),
            }
        ));
        assert!(matches!(state, UpdateState::Available(_)));
        assert!(session.delay(&state).unwrap() > FIRST_CHECK);

        let mut restarted = Session::new(&settings, |_| panic!("unexpected update task"));
        let mut idle = UpdateState::Idle;
        assert!(
            restarted
                .request(&mut idle, Request::Download("v99.0.0".into()))
                .is_err()
        );
        let delay = restarted.delay(&idle).unwrap();
        assert!(
            delay <= FIRST_CHECK,
            "pending update hidden at startup: {delay:?}"
        );
    }

    #[test]
    fn startup_reuses_only_recent_successes_for_this_version_and_channel() {
        config::isolate_data_dir();
        let mut settings = UpdateSettings::default();
        settings.set_policy(UpdatePolicy::Notify);
        let checked_at = SystemTime::now();
        let mut record = Record {
            checked_at,
            failures: 0,
            prerelease: false,
            app_version: super::super::current_version().into(),
            available_tag: None,
        };
        assert!(record.reusable_at_startup(&settings, checked_at));
        assert!(!record.reusable_at_startup(&settings, checked_at + STARTUP_COOLDOWN));
        assert!(!record.reusable_at_startup(&settings, checked_at - Duration::from_secs(1)));
        record.save(&record_path()).unwrap();
        let session = Session::new(&settings, |_| panic!());
        assert_eq!(
            session.initial_state(),
            UpdateState::UpToDate { checked_at }
        );
        assert!(session.delay(&session.initial_state()).unwrap() > FIRST_CHECK);

        record.app_version = "0.1.0".into();
        record.save(&record_path()).unwrap();
        let upgraded = Session::new(&settings, |_| panic!());
        assert_eq!(upgraded.initial_state(), UpdateState::Idle);
        assert!(upgraded.delay(&UpdateState::Idle).unwrap() <= FIRST_CHECK);

        let legacy = serde_json::json!({"checked_at":checked_at,"failures":0,"prerelease":false});
        let legacy = serde_json::from_value::<Record>(legacy).unwrap();
        assert!(!legacy.reusable_at_startup(&settings, checked_at));
    }

    #[test]
    fn skipped_release_is_not_current_or_authorized_for_automatic_installation() {
        config::isolate_data_dir();
        let mut settings = UpdateSettings::default();
        settings.set_policy(UpdatePolicy::InstallOnExit);
        let info = super::super::parse_release_json(&serde_json::json!({
            "tag_name": "v99.0.0",
            "assets": [{"name":"glosyn.exe","browser_download_url":"invalid://local-test"}]
        }))
        .unwrap();
        settings.skipped_version.clone_from(&info.tag);
        let mut session = Session::new(&settings, |_| panic!("unexpected download"));
        let mut state = UpdateState::Checking;
        let checked = || Event::Checked {
            seq: 0,
            result: Ok(Some(info.clone())),
        };
        assert!(session.accept(&mut state, checked()));
        let skipped = UpdateState::Skipped {
            tag: info.tag.clone(),
        };
        assert_eq!(state, skipped);
        assert_eq!(session.feedback(&state, false), Feedback::Silent);
        assert!(state.can_auto_check());

        let mut restarted = Session::new(&settings, |_| panic!("unexpected download"));
        assert_eq!(restarted.initial_state(), skipped);
        assert!(restarted.delay(&state).unwrap() > FIRST_CHECK);
        restarted.manual = true;
        state = UpdateState::Checking;
        assert!(restarted.accept(&mut state, checked()));
        assert_eq!(state, UpdateState::Available(info.clone()));
        assert_eq!(restarted.feedback(&state, true), Feedback::Manual);
        assert!(!settings.auto_installs(&info.tag));
        assert!(
            restarted
                .request(&mut state, Request::Skip(info.tag.clone()))
                .unwrap()
        );
        assert_eq!(state, skipped);
    }

    #[test]
    fn corrected_update_source_can_retry_after_backoff_but_not_while_local() {
        config::isolate_data_dir();
        let mut settings = UpdateSettings::default();
        settings.set_policy(UpdatePolicy::Notify);
        let mut session = Session::new(&settings, |_| panic!());
        let mut state = UpdateState::Checking;
        assert!(session.accept(
            &mut state,
            Event::Checked {
                seq: 0,
                result: Err("offline".into())
            }
        ));
        let mut restarted = Session::new(&settings, |_| panic!());
        assert!(matches!(
            restarted.initial_state(),
            UpdateState::Failed { .. }
        ));
        assert!(restarted.delay(&state).unwrap() > FIRST_CHECK);
        restarted.pause_network(&mut state, true);
        settings.mirror = config::UPDATE_MIRROR_DIRECT.into();
        restarted.reconfigure(&mut state, &settings);
        assert_eq!(restarted.delay(&state), None);
        assert!(!restarted.tick(&mut state));
        restarted.pause_network(&mut state, false);
        assert!(restarted.delay(&state).unwrap() <= Duration::from_secs(2));
    }

    #[test]
    fn update_mode_switch_rejects_a_late_background_check() {
        config::isolate_data_dir();
        let mut settings = UpdateSettings::default();
        settings.set_policy(UpdatePolicy::Notify);
        let mut session = Session::new(&settings, |_| panic!());
        let mut state = UpdateState::Checking;
        settings.set_policy(UpdatePolicy::Manual);
        assert!(session.reconfigure(&mut state, &settings));
        assert!(!session.accept(
            &mut state,
            Event::Checked {
                seq: 0,
                result: Ok(None)
            }
        ));
        assert_eq!(state, UpdateState::Idle);
        assert_eq!(session.delay(&state), None);
    }
}
