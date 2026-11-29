//! Full component initialization. Preparation is isolated from publication and
//! cancellation is cooperative; the phase lock is the commit/cancel linearization point.
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::download::{self, Policy};
use crate::error::{BoxError, ErrorCode, Result};
use crate::paths::Paths;
use crate::settings::SettingsStore;
use crate::{geo, task, tools, upgrade, util};

const RECORD_FILE: &str = "initialization.json";
const MAX_COMPONENT_BYTES: u64 = 256 * 1024 * 1024;
const VERSION_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CoreChoice {
    #[default]
    Stable,
    Alpha,
    Smart,
}
impl CoreChoice {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "" | "stable" => Ok(Self::Stable),
            "alpha" => Ok(Self::Alpha),
            "smart" => Ok(Self::Smart),
            _ => Err(BoxError::validation("core must be stable, alpha or smart")),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Alpha => "alpha",
            Self::Smart => "smart",
        }
    }
    pub fn validate(self) -> Result<()> {
        if self == Self::Smart && std::env::consts::ARCH != "aarch64" {
            return Err(BoxError::new(ErrorCode::Arch, "Smart 核心仅支持 aarch64"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartParams {
    #[serde(default)]
    pub core: CoreChoice,
    #[serde(default)]
    pub wait: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Component {
    Core,
    Geox,
    Yq,
    Curl,
}
impl Component {
    const ALL: [Self; 4] = [Self::Core, Self::Geox, Self::Yq, Self::Curl];
    fn id(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Geox => "geox",
            Self::Yq => "yq",
            Self::Curl => "curl",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Core => "mihomo 核心",
            Self::Geox => "GeoX 数据",
            Self::Yq => "yq",
            Self::Curl => "curl",
        }
    }
    fn files(self) -> &'static [&'static str] {
        match self {
            Self::Core => &["bin/mihomo"],
            Self::Geox => &["mihomo/Country.mmdb", "mihomo/GeoSite.dat"],
            Self::Yq => &["bin/yq"],
            Self::Curl => &["bin/curl"],
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct Inspection {
    id: Component,
    label: String,
    available: bool,
    exists: bool,
    state: String,
    version: Option<String>,
    detail: Option<String>,
    #[serde(skip)]
    choice: Option<CoreChoice>,
}
impl Inspection {
    fn new(id: Component, exists: bool, available: bool, detail: Option<String>) -> Self {
        Self {
            id,
            label: id.label().to_string(),
            available,
            exists,
            state: if available {
                "installed"
            } else if exists {
                "unverified"
            } else {
                "missing"
            }
            .to_string(),
            version: None,
            detail,
            choice: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComponentResult {
    id: Component,
    label: String,
    state: String,
    phase: String,
    message: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    version: u32,
    core: CoreChoice,
    components: Vec<ComponentResult>,
}
impl Progress {
    fn new(core: CoreChoice) -> Self {
        Self {
            version: 1,
            core,
            components: Component::ALL
                .into_iter()
                .map(|id| ComponentResult {
                    id,
                    label: id.label().to_string(),
                    state: "pending".to_string(),
                    phase: "preparing".to_string(),
                    message: None,
                })
                .collect(),
        }
    }
    fn update(&mut self, id: Component, state: &str, phase: &str, message: Option<String>) {
        if let Some(item) = self.components.iter_mut().find(|item| item.id == id) {
            item.state = state.to_string();
            item.phase = phase.to_string();
            item.message = message;
        }
    }
    fn save(&self, dir: &Path) -> Result<()> {
        util::atomic_write(
            &dir.join(RECORD_FILE),
            &serde_json::to_vec(self).map_err(|error| BoxError::internal(error.to_string()))?,
            0o600,
        )
    }
    fn load(dir: &Path) -> Result<Self> {
        let bytes = read_bounded(&dir.join(RECORD_FILE), 64 * 1024)?;
        let record: Self = serde_json::from_slice(&bytes)
            .map_err(|_| BoxError::validation("invalid initialization task record"))?;
        if record.version != 1
            || record.components.len() != 4
            || Component::ALL.iter().any(|id| {
                record
                    .components
                    .iter()
                    .filter(|item| item.id == *id)
                    .count()
                    != 1
            })
        {
            return Err(BoxError::validation(
                "unsupported initialization task record",
            ));
        }
        Ok(record)
    }
}

pub fn install_preflight(paths: &Paths) -> Result<Value> {
    let _execution = if paths.tasks_dir.is_dir() {
        Some(util::lock_exclusive(
            &paths.tasks_dir.join(".execution.lock"),
            false,
        )?)
    } else {
        None
    };
    let home = paths.home.to_string_lossy();
    // Catch old/orphaned runners even when a daemon died before registering PID.
    // Only match our exact root and runner argv; never report other process data.
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
            continue;
        }
        let Ok(bytes) = read_bounded(&entry.path().join("cmdline"), 64 * 1024) else {
            continue;
        };
        let args = bytes.split(|byte| *byte == 0).collect::<Vec<_>>();
        if args.iter().any(|arg| *arg == b"task-run")
            && args
                .windows(2)
                .any(|pair| pair[0] == b"--root" && pair[1] == home.as_bytes())
        {
            return Err(BoxError::new(
                ErrorCode::Busy,
                "后台任务尚未结束，请取消或等待后再安装",
            ));
        }
    }
    if task::running_count(paths)? > 0 {
        return Err(BoxError::new(
            ErrorCode::Busy,
            "后台任务尚未结束，请取消或等待后再安装",
        ));
    }
    Ok(json!({"ready": true}))
}

pub fn start(paths: &Paths, params: StartParams) -> Result<Value> {
    if fs::symlink_metadata(&paths.core_bin).is_err() {
        params.core.validate()?;
    }
    task::start(
        paths,
        task::StartParams {
            kind: "initialize".to_string(),
            arg: Some(params.core.as_str().to_string()),
            wait: params.wait,
        },
    )
}

pub fn status(paths: &Paths) -> Result<Value> {
    let native = NativeComponents;
    let components = Component::ALL
        .into_iter()
        .map(|id| native.inspect(paths, id))
        .collect::<Vec<_>>();
    let core = &components[0];
    let core_choice = if core.exists {
        core.choice
    } else {
        Some(CoreChoice::Stable)
    };
    let blockers = start_blockers(paths, core.available);
    let tasks = task::list(paths)?;
    let items = tasks["items"].as_array().cloned().unwrap_or_default();
    let active = items
        .iter()
        .find(|item| item["state"] == "running")
        .cloned();
    let last = items
        .iter()
        .find(|item| item["kind"] == "initialize")
        .cloned();
    Ok(json!({
        "complete": components.iter().all(|item| item.available),
        "core_choice": core_choice,
        "core_present": core.exists,
        "core_options": [
            {"id": "stable", "label": "mihomo 稳定版", "available": true, "reason": null},
            {"id": "alpha", "label": "mihomo Alpha", "available": true, "reason": null},
            {"id": "smart", "label": "mihomo Smart", "available": std::env::consts::ARCH == "aarch64",
                "reason": if std::env::consts::ARCH == "aarch64" { None } else { Some("仅支持 aarch64") }}
        ],
        "components": components,
        "can_start": blockers.is_empty(),
        "start_check": "prerequisites",
        "start_blockers": blockers,
        "active_task": active,
        "last_task": last,
    }))
}

pub fn prepare_task(dir: &Path, choice: CoreChoice) -> Result<()> {
    Progress::new(choice).save(dir)?;
    set_phase(dir, "preparing", true)
}

pub fn task_fields(dir: &Path) -> Result<Value> {
    let progress = Progress::load(dir)?;
    Ok(
        json!({"phase": read_text(dir, "phase"), "cancel_requested": cancel_requested(dir), "components": progress.components}),
    )
}

pub fn cancel_requested(dir: &Path) -> bool {
    dir.join("cancel_requested").exists()
}

pub fn request_cancel(dir: &Path) -> Result<()> {
    let _lock = util::lock_exclusive(&dir.join("phase.lock"), false).map_err(|error| {
        if error.code == ErrorCode::Busy {
            BoxError::new(ErrorCode::Busy, "正在发布正式文件，此阶段不可取消")
        } else {
            error
        }
    })?;
    if read_text(dir, "state") != "running" {
        return Err(BoxError::validation("task has already ended"));
    }
    if cancel_requested(dir) {
        return Ok(());
    }
    if read_text(dir, "cancelable") != "true" || read_text(dir, "phase") == "installing" {
        return Err(BoxError::new(
            ErrorCode::Busy,
            "正在发布正式文件，此阶段不可取消",
        ));
    }
    util::atomic_write(&dir.join("cancel_requested"), b"canceled\n", 0o600)?;
    set_phase(dir, "canceling", false)
}

pub fn finish_interrupted(dir: &Path, state: &str) -> Result<()> {
    if fs::symlink_metadata(dir)?.file_type().is_symlink() {
        return Err(BoxError::validation("task directory must not be a symlink"));
    }
    let _lock = util::lock_exclusive(&dir.join("phase.lock"), false)?;
    let mut progress = Progress::load(dir)?;
    for item in &mut progress.components {
        if item.state == "running" {
            item.state = state.to_string();
            item.phase = "done".to_string();
            item.message = Some(
                if state == "canceled" {
                    "用户已取消"
                } else {
                    "执行已中断，请手动补齐"
                }
                .to_string(),
            );
        }
    }
    progress.save(dir)?;
    let stage = dir.join("stage");
    if fs::symlink_metadata(&stage)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
    {
        let _ = fs::remove_dir_all(stage);
    }
    set_phase(dir, "done", false)
}

fn set_phase(dir: &Path, phase: &str, cancelable: bool) -> Result<()> {
    let pending = cancel_requested(dir) && phase != "done";
    let phase = if pending { "canceling" } else { phase };
    let cancelable = cancelable && !pending;
    util::atomic_write(&dir.join("phase"), format!("{phase}\n").as_bytes(), 0o600)?;
    util::atomic_write(
        &dir.join("cancelable"),
        if cancelable { b"true\n" } else { b"false\n" },
        0o600,
    )
}
fn read_text(dir: &Path, name: &str) -> String {
    util::read_to_string_optional(&dir.join(name))
        .ok()
        .flatten()
        .unwrap_or_default()
        .trim()
        .to_string()
}
fn checkpoint(dir: &Path) -> Result<()> {
    if cancel_requested(dir) {
        Err(BoxError::new(ErrorCode::Canceled, "初始化已取消"))
    } else {
        Ok(())
    }
}

struct StageCleanup(PathBuf);
impl Drop for StageCleanup {
    fn drop(&mut self) {
        // Constructed only from stage_root's fixed component paths, never remote paths.
        if self
            .0
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "stage")
            && fs::symlink_metadata(&self.0)
                .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
        {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

struct PreparedFile {
    relative: &'static str,
    source: PathBuf,
}
trait ComponentOperations {
    fn inspect(&self, paths: &Paths, component: Component) -> Inspection;
    fn prepare(
        &self,
        paths: &Paths,
        stage: &Paths,
        component: Component,
        choice: CoreChoice,
        policy: &Policy,
    ) -> Result<Vec<PreparedFile>>;
}
struct NativeComponents;
impl ComponentOperations for NativeComponents {
    fn inspect(&self, paths: &Paths, component: Component) -> Inspection {
        if component == Component::Geox {
            return inspect_geox(paths);
        }
        let path = paths.home.join(component.files()[0]);
        let exists = fs::symlink_metadata(&path).is_ok();
        let result = check_regular(&path, true).and_then(|_| probe_version(&path, component));
        match result {
            Ok(version) => {
                let mut status = Inspection::new(component, true, true, None);
                if component == Component::Core {
                    status.choice = parse_core_choice(&version);
                }
                status.version = Some(version);
                status
            }
            Err(error) => Inspection::new(component, exists, false, Some(error.message)),
        }
    }
    fn prepare(
        &self,
        paths: &Paths,
        stage: &Paths,
        component: Component,
        choice: CoreChoice,
        policy: &Policy,
    ) -> Result<Vec<PreparedFile>> {
        let mut files = Vec::new();
        if component == Component::Geox {
            for (relative, url) in [
                ("mihomo/Country.mmdb", geo::GEOIP_URL),
                ("mihomo/GeoSite.dat", geo::GEOSITE_URL),
            ] {
                if fs::symlink_metadata(paths.home.join(relative)).is_ok() {
                    continue;
                }
                let source = stage.home.join(relative);
                download::download_to_file(&source, url, policy, None)?;
                validate_geo(&source, relative.ends_with(".mmdb"))?;
                files.push(PreparedFile { relative, source });
            }
            return Ok(files);
        }
        match component {
            Component::Core if choice == CoreChoice::Smart => {
                tools::update_mihomo_smart(stage, policy)?;
            }
            Component::Core => {
                tools::update_mihomo(stage, policy)?;
            }
            Component::Yq => {
                tools::update_yq(stage, policy)?;
            }
            Component::Curl => {
                tools::update_curl(stage, policy)?;
            }
            Component::Geox => unreachable!(),
        }
        let relative = component.files()[0];
        let source = stage.home.join(relative);
        check_regular(&source, true)?;
        validate_elf(&source)?;
        probe_version(&source, component)?;
        files.push(PreparedFile { relative, source });
        Ok(files)
    }
}

pub fn run(paths: &Paths, id: &str, choice: CoreChoice, policy: &Policy) -> Result<Value> {
    run_with(paths, id, choice, policy, &NativeComponents)
}

fn run_with(
    paths: &Paths,
    id: &str,
    choice: CoreChoice,
    policy: &Policy,
    operations: &impl ComponentOperations,
) -> Result<Value> {
    let dir = paths.tasks_dir.join(id);
    let mut progress = Progress::load(&dir)?;
    let mut policy = policy.clone();
    policy.allow_http = false;
    policy.cancel_file = Some(dir.join("cancel_requested"));
    let mut failed = false;
    for component in Component::ALL {
        checkpoint(&dir)?;
        let inspection = operations.inspect(paths, component);
        if inspection.available {
            progress.update(
                component,
                "skipped",
                "done",
                Some("复用已有可用组件".to_string()),
            );
            progress.save(&dir)?;
            continue;
        }
        if inspection.exists && inspection.state == "unverified" {
            failed = true;
            progress.update(
                component,
                "failed",
                "done",
                Some(
                    inspection
                        .detail
                        .unwrap_or_else(|| "已有文件未通过验证，请显式处理后重试".to_string()),
                ),
            );
            progress.save(&dir)?;
            continue;
        }
        progress.update(component, "running", "preparing", None);
        progress.save(&dir)?;
        let result = (|| -> Result<()> {
            let stage = stage_root(paths, &dir, component, choice)?;
            let _cleanup = StageCleanup(stage.home.clone());
            set_phase(&dir, "downloading", true)?;
            progress.update(component, "running", "downloading", None);
            progress.save(&dir)?;
            let files = operations.prepare(paths, &stage, component, choice, &policy)?;
            checkpoint(&dir)?;
            set_phase(&dir, "verifying", true)?;
            progress.update(component, "running", "verifying", None);
            progress.save(&dir)?;
            if files.is_empty() {
                return Err(BoxError::new(ErrorCode::Content, "组件没有可发布内容"));
            }
            for file in &files {
                if !component.files().contains(&file.relative)
                    || !file.source.starts_with(&stage.home)
                {
                    return Err(BoxError::validation(
                        "component publication is outside its allowed paths",
                    ));
                }
                check_regular(&file.source, component != Component::Geox)?;
                fs::set_permissions(
                    &file.source,
                    fs::Permissions::from_mode(if component == Component::Geox {
                        0o644
                    } else {
                        0o755
                    }),
                )?;
                File::open(&file.source)?.sync_all()?;
            }
            {
                let _commit = util::lock_exclusive(&dir.join("phase.lock"), true)?;
                checkpoint(&dir)?;
                set_phase(&dir, "installing", false)?;
                progress.update(component, "running", "installing", None);
                progress.save(&dir)?;
                for file in &files {
                    let target = paths.home.join(file.relative);
                    let parent = target
                        .parent()
                        .ok_or_else(|| BoxError::internal("component has no parent"))?;
                    util::ensure_dir(parent, false)?;
                    // Both locations are below the same home. A hard link publishes a
                    // complete inode atomically and never overwrites an existing target.
                    fs::hard_link(&file.source, &target).map_err(|error| {
                        BoxError::from(error)
                            .with_detail(format!("cannot safely publish {}", file.relative))
                    })?;
                    File::open(parent)?.sync_all()?;
                }
                progress.update(component, "success", "done", None);
                progress.save(&dir)?;
                set_phase(&dir, "preparing", true)?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => println!("{}：安装完成", component.label()),
            Err(error) if error.code == ErrorCode::Canceled || cancel_requested(&dir) => {
                progress.update(
                    component,
                    "canceled",
                    "done",
                    Some("用户已取消".to_string()),
                );
                progress.save(&dir)?;
                set_phase(&dir, "done", false)?;
                return Err(BoxError::new(ErrorCode::Canceled, "初始化已取消"));
            }
            Err(error) => {
                failed = true;
                let message = error.message.clone();
                eprintln!("{}：{}", component.label(), message);
                progress.update(component, "failed", "done", Some(message));
                progress.save(&dir)?;
                set_phase(&dir, "preparing", true)?;
            }
        }
    }
    // Final success and a cancellation request share the same linearization lock.
    let _finish = util::lock_exclusive(&dir.join("phase.lock"), true)?;
    checkpoint(&dir)?;
    set_phase(&dir, "done", false)?;
    if failed {
        return Err(BoxError::new(
            ErrorCode::Content,
            "部分组件未完成，请查看逐项结果并手动补齐",
        ));
    }
    Ok(json!({"complete": true, "components": progress.components}))
}

fn stage_root(
    paths: &Paths,
    dir: &Path,
    component: Component,
    choice: CoreChoice,
) -> Result<Paths> {
    let home = dir.join("stage").join(component.id());
    for path in [dir.join("stage"), home.clone()] {
        if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(BoxError::validation(
                "staging directory must not be a symlink",
            ));
        }
        util::ensure_dir(&path, true)?;
    }
    let stage = Paths::new(home);
    for (source, target) in [
        (&paths.defaults, &stage.defaults),
        (&paths.schema, &stage.schema),
    ] {
        if source.is_file() {
            fs::copy(source, target)?;
        }
    }
    let store = SettingsStore::open(paths.clone())?;
    let mut settings = store.load()?;
    settings.insert(
        "mihomo_stable".to_string(),
        json!(if choice == CoreChoice::Alpha {
            "disable"
        } else {
            "enable"
        }),
    );
    util::atomic_write(
        &stage.settings,
        &serde_json::to_vec(&settings).map_err(|error| BoxError::internal(error.to_string()))?,
        0o600,
    )?;
    util::ensure_dir(&stage.home.join("bin"), true)?;
    util::ensure_dir(&stage.home.join("mihomo"), true)?;
    stage.ensure_run_dir()?;
    Ok(stage)
}

fn check_regular(path: &Path, executable: bool) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| BoxError::from(error).with_detail(path.display().to_string()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(BoxError::validation("组件必须是普通文件，不能是符号链接"));
    }
    if metadata.len() == 0 || metadata.len() > MAX_COMPONENT_BYTES {
        return Err(BoxError::new(ErrorCode::Content, "组件为空或超过大小限制"));
    }
    if executable && metadata.permissions().mode() & 0o111 == 0 {
        return Err(BoxError::validation("组件没有执行权限"));
    }
    Ok(())
}

fn probe_version(path: &Path, component: Component) -> Result<String> {
    let arg = if component == Component::Core {
        "-v"
    } else {
        "--version"
    };
    let mut child = Command::new(path)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| BoxError::validation("已有组件无法执行版本检查"))?;
    let mut output = child
        .stdout
        .take()
        .ok_or_else(|| BoxError::internal("version probe has no stdout"))?;
    // A bounded non-blocking pipe prevents verbose output or an inherited pipe
    // in a wrapper's descendant from hanging a read-only status request.
    let flags = unsafe { libc::fcntl(output.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(output.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        let error = std::io::Error::last_os_error();
        let _ = child.kill();
        let _ = child.wait();
        return Err(BoxError::from(error));
    }
    let deadline = Instant::now() + VERSION_TIMEOUT;
    let mut bytes = Vec::new();
    loop {
        if let Err(error) = drain_version(&mut output, &mut bytes) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        if let Some(exit) = child.try_wait()? {
            drain_version(&mut output, &mut bytes)?;
            let text = String::from_utf8_lossy(&bytes)
                .trim()
                .chars()
                .take(300)
                .filter(|character| !character.is_control() || *character == '\n')
                .collect::<String>();
            let lower = text.to_ascii_lowercase();
            let valid = match component {
                Component::Core => lower.starts_with("mihomo") || lower.starts_with("clash.meta"),
                Component::Yq => lower.starts_with("yq ") || lower.starts_with("yq("),
                Component::Curl => lower.starts_with("curl "),
                Component::Geox => false,
            };
            if exit.success() && valid {
                return Ok(text);
            }
            return Err(BoxError::validation(
                "已有文件未通过组件身份检查，不会隐式覆盖",
            ));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(BoxError::new(
                ErrorCode::Timeout,
                "组件版本检查超时，不会隐式覆盖",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn drain_version(reader: &mut impl Read, bytes: &mut Vec<u8>) -> Result<()> {
    let mut buffer = [0u8; 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                if bytes.len() + count > 4096 {
                    return Err(BoxError::new(ErrorCode::Content, "组件版本输出超过限制"));
                }
                bytes.extend_from_slice(&buffer[..count]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(BoxError::from(error)),
        }
    }
}

fn parse_core_choice(version: &str) -> Option<CoreChoice> {
    let lower = version.to_ascii_lowercase();
    if lower.contains("smart") {
        Some(CoreChoice::Smart)
    } else if lower.contains("alpha") || lower.contains("prerelease") {
        Some(CoreChoice::Alpha)
    } else if lower.split_whitespace().any(|token| {
        token.starts_with('v') && token.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
    }) {
        Some(CoreChoice::Stable)
    } else {
        None
    }
}

fn validate_elf(path: &Path) -> Result<()> {
    let mut header = [0u8; 20];
    File::open(path)?
        .read_exact(&mut header)
        .map_err(|_| BoxError::new(ErrorCode::Content, "核心/工具不是有效 ELF 文件"))?;
    if &header[..4] != b"\x7fELF" || header[5] != 1 {
        return Err(BoxError::new(
            ErrorCode::Content,
            "核心/工具不是支持的 ELF 文件",
        ));
    }
    let (machine, class) = match std::env::consts::ARCH {
        "aarch64" => (183, 2),
        "x86_64" => (62, 2),
        "arm" => (40, 1),
        "x86" => (3, 1),
        _ => return Err(BoxError::new(ErrorCode::Arch, "不支持当前架构")),
    };
    if u16::from_le_bytes([header[18], header[19]]) != machine || header[4] != class {
        return Err(BoxError::new(ErrorCode::Arch, "下载组件的架构与设备不匹配"));
    }
    Ok(())
}

fn inspect_geox(paths: &Paths) -> Inspection {
    let checks = [
        (paths.geoip_file.clone(), true),
        (paths.geosite_file.clone(), false),
    ];
    let mut exists = false;
    let mut missing = false;
    let mut invalid = false;
    let mut messages = Vec::new();
    for (path, mmdb) in checks {
        if fs::symlink_metadata(&path).is_err() {
            missing = true;
            messages.push(format!(
                "缺少 {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
        } else {
            exists = true;
            if let Err(error) = validate_geo(&path, mmdb) {
                invalid = true;
                messages.push(error.message);
            }
        }
    }
    let mut status = Inspection::new(
        Component::Geox,
        exists,
        !missing && !invalid,
        if messages.is_empty() {
            None
        } else {
            Some(messages.join("；"))
        },
    );
    if missing && !invalid {
        status.state = "missing".to_string();
    }
    status
}

fn validate_geo(path: &Path, mmdb: bool) -> Result<()> {
    check_regular(path, false)?;
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if mmdb {
        let tail_size = size.min(128 * 1024);
        file.seek(SeekFrom::Start(size - tail_size))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let magic = b"\xab\xcd\xefMaxMind.com";
        if !bytes.windows(magic.len()).any(|window| window == magic) {
            return Err(BoxError::new(
                ErrorCode::Content,
                "Country.mmdb 未通过格式检查",
            ));
        }
    } else {
        let mut groups = 0;
        while file.stream_position()? < size {
            if read_varint(&mut file)? != 10 {
                return Err(BoxError::new(
                    ErrorCode::Content,
                    "GeoSite.dat 未通过格式检查",
                ));
            }
            let length = read_varint(&mut file)?;
            let start = file.stream_position()?;
            let end = start
                .checked_add(length)
                .filter(|end| *end <= size)
                .ok_or_else(|| BoxError::new(ErrorCode::Content, "GeoSite.dat 内容已截断"))?;
            if length < 3 || read_varint(&mut file)? != 10 {
                return Err(BoxError::new(
                    ErrorCode::Content,
                    "GeoSite.dat 缺少分组标识",
                ));
            }
            let country_length = read_varint(&mut file)?;
            if country_length == 0
                || country_length > 128
                || file.stream_position()?.saturating_add(country_length) > end
            {
                return Err(BoxError::new(
                    ErrorCode::Content,
                    "GeoSite.dat 分组标识无效",
                ));
            }
            let mut country = vec![0u8; country_length as usize];
            file.read_exact(&mut country)?;
            // CountryCode is an opaque protobuf string, not an identifier grammar.
            // Upstream selectors such as GEOLOCATION-!CN are legitimate.
            if std::str::from_utf8(&country).map_or(true, |name| name.chars().any(char::is_control))
            {
                return Err(BoxError::new(
                    ErrorCode::Content,
                    "GeoSite.dat 分组标识无效",
                ));
            }
            file.seek(SeekFrom::Start(end))?;
            groups += 1;
            if groups > 10000 {
                return Err(BoxError::new(
                    ErrorCode::Content,
                    "GeoSite.dat 分组超过限制",
                ));
            }
        }
        if groups == 0 {
            return Err(BoxError::new(ErrorCode::Content, "GeoSite.dat 没有分组"));
        }
    }
    Ok(())
}
fn read_varint(reader: &mut impl Read) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let mut byte = [0u8; 1];
        reader
            .read_exact(&mut byte)
            .map_err(|_| BoxError::new(ErrorCode::Content, "Geo 数据已截断"))?;
        if shift == 63 && byte[0] > 1 {
            break;
        }
        value |= u64::from(byte[0] & 0x7f) << shift;
        if byte[0] & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(BoxError::new(ErrorCode::Content, "Geo 数据长度无效"))
}
fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(BoxError::new(ErrorCode::Content, "文件超过读取限制"));
    }
    Ok(bytes)
}

fn start_blockers(paths: &Paths, core_available: bool) -> Vec<String> {
    let mut blockers = Vec::new();
    if !core_available {
        blockers.push("核心缺少或未通过身份检查".to_string());
    }
    let config = read_bounded(&paths.config, 4 * 1024 * 1024)
        .ok()
        .and_then(|bytes| serde_yaml::from_slice::<serde_yaml::Value>(&bytes).ok());
    let Some(config) = config.filter(serde_yaml::Value::is_mapping) else {
        blockers.push("配置缺少或 YAML 格式无效".to_string());
        return blockers;
    };
    match upgrade::status(paths) {
        Ok(state) if state["required"] == true && state["confirmed"] != true => {
            blockers.push("需要先确认既有升级".to_string())
        }
        Err(_) => blockers.push("升级确认状态无法读取".to_string()),
        _ => {}
    }
    let text = serde_yaml::to_string(&config)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if (text.contains("geosite,") || text.contains("geosite:"))
        && validate_geo(&paths.geosite_file, false).is_err()
    {
        blockers.push("配置需要有效的 GeoSite.dat".to_string());
    }
    if text.contains("geoip,") || text.contains("geoip:") {
        let geodata = config
            .get("geodata-mode")
            .and_then(serde_yaml::Value::as_bool)
            .unwrap_or(false);
        if geodata {
            if check_regular(&paths.home.join("mihomo/GeoIP.dat"), false).is_err() {
                blockers.push("当前配置需要 GeoIP.dat（不是 Country.mmdb）".to_string());
            }
        } else if validate_geo(&paths.geoip_file, true).is_err() {
            blockers.push("配置需要有效的 Country.mmdb".to_string());
        }
    }
    if let Some(providers) = config
        .get("rule-providers")
        .and_then(serde_yaml::Value::as_mapping)
    {
        for provider in providers.values() {
            if provider.get("type").and_then(serde_yaml::Value::as_str) == Some("file") {
                if let Some(relative) = provider.get("path").and_then(serde_yaml::Value::as_str) {
                    let path = Path::new(relative);
                    let path = if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        paths.home.join("mihomo").join(path)
                    };
                    if check_regular(&path, false).is_err() {
                        blockers.push("配置中的本地规则文件缺少或不可用".to_string());
                    }
                }
            }
        }
    }
    blockers
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn root() -> Paths {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let home = std::env::temp_dir().join(format!("box-init-{}-{suffix}", std::process::id()));
        fs::create_dir_all(home.join("bin")).expect("bin");
        fs::create_dir_all(home.join("mihomo")).expect("mihomo");
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        for name in ["settings.default.json", "settings.schema.json"] {
            fs::copy(repo.join("box").join(name), home.join(name)).expect("fixture");
        }
        fs::copy(
            home.join("settings.default.json"),
            home.join("settings.json"),
        )
        .expect("settings");
        fs::write(home.join("mihomo/config.yaml"), "rules: []\n").expect("config");
        Paths::new(home)
    }
    fn script(path: &Path, output: &str) {
        fs::write(path, format!("#!/bin/sh\nprintf '%s\\n' '{output}'\n")).expect("script");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("mode");
    }
    fn task_fixture(paths: &Paths, core: CoreChoice) -> PathBuf {
        let dir = paths.tasks_dir.join("20261128120000-1");
        util::ensure_dir(&dir, true).expect("dir");
        util::atomic_write(&dir.join("state"), b"running\n", 0o600).expect("state");
        prepare_task(&dir, core).expect("record");
        dir
    }
    fn geo_fixture(path: &Path, mmdb: bool) {
        fs::write(
            path,
            if mmdb {
                b"fixture\xab\xcd\xefMaxMind.com".as_slice()
            } else {
                b"\x0a\x04\x0a\x02CN".as_slice()
            },
        )
        .expect("geo");
    }

    #[test]
    fn existing_alpha_and_unknown_core_are_reused_without_default_overwrite() {
        let paths = root();
        script(&paths.core_bin, "Mihomo Meta alpha-test");
        let core = NativeComponents.inspect(&paths, Component::Core);
        assert!(core.available);
        assert_eq!(core.choice, Some(CoreChoice::Alpha));
        script(&paths.core_bin, "Mihomo custom-build");
        let core = NativeComponents.inspect(&paths, Component::Core);
        assert!(core.available);
        assert_eq!(core.choice, None);
        let _ = fs::remove_dir_all(paths.home);
    }
    #[test]
    fn symlinks_empty_and_wrong_identity_are_not_installed() {
        let paths = root();
        let other = paths.home.join("other");
        script(&other, "Mihomo Meta v1.2.3");
        symlink(&other, &paths.core_bin).expect("link");
        let core = NativeComponents.inspect(&paths, Component::Core);
        assert!(core.exists);
        assert!(!core.available);
        assert_eq!(core.state, "unverified");
        fs::remove_file(&paths.core_bin).expect("remove fixture link");
        script(&paths.core_bin, "not-a-core");
        assert!(!NativeComponents.inspect(&paths, Component::Core).available);
        fs::write(&paths.core_bin, []).expect("empty");
        assert!(!NativeComponents.inspect(&paths, Component::Core).available);
        let _ = fs::remove_dir_all(paths.home);
    }
    #[test]
    fn downloaded_elf_checks_magic_class_and_native_machine() {
        let paths = root();
        let (machine, class): (u16, u8) = match std::env::consts::ARCH {
            "aarch64" => (183, 2),
            "x86_64" => (62, 2),
            "arm" => (40, 1),
            "x86" => (3, 1),
            _ => return,
        };
        let mut header = [0u8; 20];
        header[..4].copy_from_slice(b"\x7fELF");
        header[4] = class;
        header[5] = 1;
        header[18..20].copy_from_slice(&machine.to_le_bytes());
        fs::write(&paths.core_bin, header).expect("header");
        validate_elf(&paths.core_bin).expect("native header");
        header[18] ^= 0xff;
        fs::write(&paths.core_bin, header).expect("wrong machine");
        assert_eq!(
            validate_elf(&paths.core_bin)
                .expect_err("foreign header")
                .code,
            ErrorCode::Arch
        );
        fs::write(&paths.core_bin, b"<html>error</html>").expect("bad download");
        assert!(validate_elf(&paths.core_bin).is_err());
        let _ = fs::remove_dir_all(paths.home);
    }

    #[test]
    fn version_probe_output_is_bounded_without_pipe_deadlock() {
        let paths = root();
        script(&paths.core_bin, &format!("Mihomo {}", "x".repeat(6000)));
        let start = Instant::now();
        assert_eq!(
            probe_version(&paths.core_bin, Component::Core)
                .expect_err("verbose output")
                .code,
            ErrorCode::Content
        );
        assert!(start.elapsed() < VERSION_TIMEOUT);
        let _ = fs::remove_dir_all(paths.home);
    }

    #[test]
    fn geox_is_partial_until_both_files_are_valid() {
        let paths = root();
        geo_fixture(&paths.geoip_file, true);
        let geo = inspect_geox(&paths);
        assert!(!geo.available);
        assert_eq!(geo.state, "missing");
        geo_fixture(&paths.geosite_file, false);
        assert!(inspect_geox(&paths).available);
        fs::write(&paths.geosite_file, b"<html>error</html>").expect("invalid");
        assert_eq!(inspect_geox(&paths).state, "unverified");
        let _ = fs::remove_dir_all(paths.home);
    }
    #[test]
    fn geosite_accepts_upstream_negated_selectors_and_rejects_invalid_utf8() {
        let paths = root();
        for name in ["GEOLOCATION-!CN", "CATEGORY-AI-!CN", "自定义分组"] {
            let mut group = vec![10, name.len() as u8];
            group.extend_from_slice(name.as_bytes());
            let mut data = vec![10, group.len() as u8];
            data.extend(group);
            fs::write(&paths.geosite_file, data).expect("selector fixture");
            validate_geo(&paths.geosite_file, false).expect("valid opaque selector");
        }
        fs::write(&paths.geosite_file, [10, 3, 10, 1, 0xff]).expect("invalid UTF-8 fixture");
        assert!(validate_geo(&paths.geosite_file, false).is_err());
        let _ = fs::remove_dir_all(paths.home);
    }

    #[test]
    fn optional_tools_do_not_block_basic_start_prerequisites() {
        let paths = root();
        script(&paths.core_bin, "Mihomo Meta v1.2.3");
        assert!(start_blockers(&paths, true).is_empty());
        fs::write(&paths.config, "rules: [GEOSITE,cn,DIRECT]\n").expect("config");
        // A real structured rule requires GeoSite; ordinary no-Geo config does not.
        fs::write(&paths.config, "rules:\n  - GEOSITE,cn,DIRECT\n").expect("config");
        assert!(!start_blockers(&paths, true).is_empty());
        let _ = fs::remove_dir_all(paths.home);
    }
    #[test]
    fn cancel_is_cooperative_and_commit_lock_blocks_stale_requests() {
        let paths = root();
        let dir = task_fixture(&paths, CoreChoice::Stable);
        let commit = util::lock_exclusive(&dir.join("phase.lock"), true).expect("lock");
        assert_eq!(
            request_cancel(&dir).expect_err("protected").code,
            ErrorCode::Busy
        );
        assert!(!cancel_requested(&dir));
        drop(commit);
        request_cancel(&dir).expect("request");
        assert!(cancel_requested(&dir));
        assert_eq!(read_text(&dir, "state"), "running");
        assert_eq!(read_text(&dir, "phase"), "canceling");
        let _ = fs::remove_dir_all(paths.home);
    }
    #[test]
    fn interrupted_progress_keeps_success_and_marks_only_running_item() {
        let paths = root();
        let dir = task_fixture(&paths, CoreChoice::Stable);
        let mut progress = Progress::load(&dir).expect("record");
        progress.update(Component::Core, "success", "done", None);
        progress.update(Component::Geox, "running", "downloading", None);
        progress.save(&dir).expect("save");
        finish_interrupted(&dir, "interrupted").expect("finish");
        let record = Progress::load(&dir).expect("record");
        assert_eq!(record.components[0].state, "success");
        assert_eq!(record.components[1].state, "interrupted");
        assert_eq!(record.components[2].state, "pending");
        let _ = fs::remove_dir_all(paths.home);
    }

    struct FakeOperations {
        fail: Option<Component>,
        calls: RefCell<Vec<Component>>,
        cancel: bool,
        race: bool,
    }
    impl ComponentOperations for FakeOperations {
        fn inspect(&self, paths: &Paths, component: Component) -> Inspection {
            let available = component
                .files()
                .iter()
                .all(|file| paths.home.join(file).is_file());
            Inspection::new(component, available, available, None)
        }
        fn prepare(
            &self,
            paths: &Paths,
            stage: &Paths,
            component: Component,
            _choice: CoreChoice,
            policy: &Policy,
        ) -> Result<Vec<PreparedFile>> {
            self.calls.borrow_mut().push(component);
            if self.fail == Some(component) {
                return Err(BoxError::new(ErrorCode::Download, "fixture failure"));
            }
            let mut files = Vec::new();
            for relative in component.files() {
                let source = stage.home.join(relative);
                fs::write(&source, b"prepared-component").expect("prepared");
                fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).expect("mode");
                files.push(PreparedFile { relative, source });
            }
            if self.cancel {
                util::atomic_write(
                    policy.cancel_file.as_ref().expect("cancel path"),
                    b"canceled\n",
                    0o600,
                )?;
            }
            if self.race && component == Component::Core {
                fs::write(&paths.core_bin, b"external-content").expect("race");
            }
            Ok(files)
        }
    }
    #[test]
    fn partial_failure_retains_successes_and_retry_skips_them() {
        let paths = root();
        let dir = task_fixture(&paths, CoreChoice::Stable);
        let operations = FakeOperations {
            fail: Some(Component::Curl),
            calls: RefCell::new(Vec::new()),
            cancel: false,
            race: false,
        };
        assert!(run_with(
            &paths,
            "20261128120000-1",
            CoreChoice::Stable,
            &Policy::default(),
            &operations
        )
        .is_err());
        assert!(paths.core_bin.is_file());
        assert!(paths.geoip_file.is_file());
        assert!(paths.home.join("bin/yq").is_file());
        assert!(!paths.home.join("bin/curl").exists());
        let progress = Progress::load(&dir).expect("record");
        assert_eq!(progress.components[0].state, "success");
        assert_eq!(progress.components[3].state, "failed");
        prepare_task(&dir, CoreChoice::Stable).expect("reset fixture");
        let retry = FakeOperations {
            fail: None,
            calls: RefCell::new(Vec::new()),
            cancel: false,
            race: false,
        };
        run_with(
            &paths,
            "20261128120000-1",
            CoreChoice::Stable,
            &Policy::default(),
            &retry,
        )
        .expect("retry");
        assert_eq!(*retry.calls.borrow(), [Component::Curl]);
        let _ = fs::remove_dir_all(paths.home);
    }
    #[test]
    fn accepted_cancel_does_not_publish_or_start_remaining_components() {
        let paths = root();
        task_fixture(&paths, CoreChoice::Stable);
        let operations = FakeOperations {
            fail: None,
            calls: RefCell::new(Vec::new()),
            cancel: true,
            race: false,
        };
        let error = run_with(
            &paths,
            "20261128120000-1",
            CoreChoice::Stable,
            &Policy::default(),
            &operations,
        )
        .expect_err("cancel");
        assert_eq!(error.code, ErrorCode::Canceled);
        assert!(!paths.core_bin.exists());
        assert_eq!(*operations.calls.borrow(), [Component::Core]);
        let _ = fs::remove_dir_all(paths.home);
    }
    #[test]
    fn publication_never_clobbers_a_file_created_after_inspection() {
        let paths = root();
        task_fixture(&paths, CoreChoice::Stable);
        let operations = FakeOperations {
            fail: None,
            calls: RefCell::new(Vec::new()),
            cancel: false,
            race: true,
        };
        assert!(run_with(
            &paths,
            "20261128120000-1",
            CoreChoice::Stable,
            &Policy::default(),
            &operations
        )
        .is_err());
        assert_eq!(
            fs::read(&paths.core_bin).expect("core"),
            b"external-content"
        );
        let _ = fs::remove_dir_all(paths.home);
    }
    #[test]
    fn invalid_core_choice_and_html_binary_are_rejected() {
        assert!(CoreChoice::parse("stable smart").is_err());
        let paths = root();
        fs::write(&paths.core_bin, b"<html>not an ELF download</html>").expect("html");
        assert!(validate_elf(&paths.core_bin).is_err());
        let _ = fs::remove_dir_all(paths.home);
    }
}
