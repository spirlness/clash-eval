//! 自动探测本机 Clash 客户端环境并生成安全初始化配置（`cnodes init`）。
//!
//! 只读探测本机 Clash Verge / Clash Verge Rev / Mihomo Party 的目录与配置，
//! 生成 `config/settings.yaml`、随机 `phone.token`、电脑端种子订阅及离线 `Country.mmdb`。
//! 不会修改任何外部 Clash 客户端文件。

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::config;
use crate::mmdb::CountryDb;
use crate::phone_output::validate_phone_token;
use crate::types::InitArgs;
use crate::util::{dump_yaml, load_yaml, log, random_hex_token};

/// 可注入的环境候选路径集合，便于单元测试离线模拟。
#[derive(Debug, Clone, Default)]
pub struct ProbeEnv {
    pub exe_candidates: Vec<PathBuf>,
    pub clash_dir_candidates: Vec<PathBuf>,
    pub mmdb_candidates: Vec<PathBuf>,
}

impl ProbeEnv {
    /// 从当前系统环境变量与常见安装路径收集候选。
    pub fn from_system() -> Self {
        let mut exe_candidates = Vec::new();
        let mut clash_dir_candidates = Vec::new();
        let mut mmdb_candidates = Vec::new();

        #[cfg(windows)]
        {
            for var in ["ProgramFiles", "ProgramFiles(x86)"] {
                if let Some(base) = std::env::var_os(var).map(PathBuf::from) {
                    exe_candidates.push(base.join("Clash Verge").join("verge-mihomo.exe"));
                    exe_candidates.push(base.join("Clash Verge").join("verge-mihomo-alpha.exe"));
                    exe_candidates.push(base.join("Clash Verge").join("mihomo.exe"));
                    exe_candidates.push(
                        base.join("Mihomo Party")
                            .join("resources/sidecar/mihomo.exe"),
                    );
                    exe_candidates.push(
                        base.join("Mihomo Party")
                            .join("resources/sidecar/mihomo-alpha.exe"),
                    );
                }
            }
            if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
                exe_candidates.push(
                    local
                        .join("Programs")
                        .join("Clash Verge")
                        .join("verge-mihomo.exe"),
                );
                exe_candidates.push(
                    local
                        .join("Programs")
                        .join("Clash Verge")
                        .join("verge-mihomo-alpha.exe"),
                );
                exe_candidates.push(
                    local
                        .join("Programs")
                        .join("clash-verge")
                        .join("verge-mihomo.exe"),
                );
                exe_candidates.push(
                    local
                        .join("Programs")
                        .join("clash-verge")
                        .join("verge-mihomo-alpha.exe"),
                );
                exe_candidates.push(
                    local
                        .join("Programs")
                        .join("Mihomo Party")
                        .join("resources/sidecar/mihomo.exe"),
                );
                exe_candidates.push(
                    local
                        .join("Programs")
                        .join("Mihomo Party")
                        .join("resources/sidecar/mihomo-alpha.exe"),
                );
                clash_dir_candidates.push(local.join("io.github.clash-verge-rev.clash-verge-rev"));
                clash_dir_candidates.push(local.join("clash-verge"));
            }
            if let Some(roaming) = std::env::var_os("APPDATA").map(PathBuf::from) {
                clash_dir_candidates
                    .push(roaming.join("io.github.clash-verge-rev.clash-verge-rev"));
                clash_dir_candidates.push(roaming.join("clash-verge"));
                clash_dir_candidates.push(roaming.join("mihomo-party"));
            }
            if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
                exe_candidates
                    .push(home.join("scoop/apps/clash-verge-rev/current/verge-mihomo.exe"));
                exe_candidates
                    .push(home.join("scoop/apps/clash-verge-rev/current/verge-mihomo-alpha.exe"));
                exe_candidates.push(home.join("scoop/shims/mihomo.exe"));
                clash_dir_candidates.push(home.join(".config/clash-verge"));
                clash_dir_candidates.push(home.join(".config/mihomo"));
                mmdb_candidates.push(home.join(".config/mihomo/Country.mmdb"));
            }
        }

        #[cfg(not(windows))]
        {
            exe_candidates.push(PathBuf::from("/usr/local/bin/mihomo"));
            exe_candidates.push(PathBuf::from("/usr/bin/mihomo"));
            exe_candidates.push(PathBuf::from("/opt/clash-verge/verge-mihomo"));
            if let Some(xdg_config) = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
            {
                clash_dir_candidates
                    .push(xdg_config.join("io.github.clash-verge-rev.clash-verge-rev"));
                clash_dir_candidates.push(xdg_config.join("clash-verge-rev"));
                clash_dir_candidates.push(xdg_config.join("clash-verge"));
                clash_dir_candidates.push(xdg_config.join("mihomo-party"));
                clash_dir_candidates.push(xdg_config.join("mihomo"));
                mmdb_candidates.push(xdg_config.join("mihomo/Country.mmdb"));
                mmdb_candidates.push(xdg_config.join("mihomo-party/Country.mmdb"));
            }
            if let Some(xdg_data) = std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
            {
                clash_dir_candidates
                    .push(xdg_data.join("io.github.clash-verge-rev.clash-verge-rev"));
            }
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                exe_candidates.push(home.join(".local/bin/verge-mihomo"));
                exe_candidates.push(home.join(".local/bin/mihomo"));
                clash_dir_candidates
                    .push(home.join(".local/share/io.github.clash-verge-rev.clash-verge-rev"));
                clash_dir_candidates
                    .push(home.join(".config/io.github.clash-verge-rev.clash-verge-rev"));
                clash_dir_candidates.push(home.join(".config/clash-verge-rev"));
                clash_dir_candidates.push(home.join(".config/clash-verge"));
                clash_dir_candidates.push(home.join(".config/mihomo-party"));
                clash_dir_candidates.push(home.join(".config/mihomo"));
                mmdb_candidates.push(home.join(".config/mihomo/Country.mmdb"));
                mmdb_candidates.push(home.join(".config/mihomo-party/Country.mmdb"));
            }
        }

        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                for bin in ["verge-mihomo.exe", "mihomo.exe", "verge-mihomo", "mihomo"] {
                    exe_candidates.push(dir.join(bin));
                }
            }
        }

        Self {
            exe_candidates,
            clash_dir_candidates,
            mmdb_candidates,
        }
    }
}

/// 初始化执行结果摘要（不含明文密钥）。
#[derive(Debug, Clone)]
pub struct InitReport {
    pub config_path: PathBuf,
    pub wrote: bool,
    pub clash_exe: Option<PathBuf>,
    pub clash_dir: Option<PathBuf>,
    pub controller: String,
    pub secret_set: bool,
    pub profile: Option<PathBuf>,
    pub runtime: Option<PathBuf>,
    pub subscription: PathBuf,
    pub mmdb: Option<PathBuf>,
    pub phone_token_len: usize,
    pub warnings: Vec<String>,
}

/// 使用系统探测环境执行初始化。
pub fn run(root: &Path, config_target: Option<&Path>, args: &InitArgs) -> Result<InitReport> {
    let env = ProbeEnv::from_system();
    run_with_env(root, config_target, args, &env)
}

/// 使用给定探测环境执行初始化（只读探测外部目录，按需写出本机配置）。
pub fn run_with_env(
    root: &Path,
    config_target: Option<&Path>,
    args: &InitArgs,
    env: &ProbeEnv,
) -> Result<InitReport> {
    let mut plan = prepare(root, config_target, args, env)?;
    if !args.dry_run {
        plan.commit()?;
    }
    let r = plan.report();
    print_summary(
        &r.config_path,
        r.wrote,
        r.clash_exe.as_deref(),
        r.clash_dir.as_deref(),
        &r.controller,
        r.secret_set,
        r.profile.as_deref(),
        r.runtime.as_deref(),
        &r.subscription,
        r.mmdb.as_deref(),
        r.phone_token_len,
        &r.warnings,
    );
    Ok(plan.report)
}

/// Validated, private initialization state. It contains credentials and must never be logged.
pub struct InitPlan {
    report: InitReport,
    original: Option<Vec<u8>>,
    settings: Value,
    target_mmdb: PathBuf,
    dry_run: bool,
}

fn snapshot(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl InitPlan {
    pub fn report(&self) -> &InitReport {
        &self.report
    }
    pub fn replacing(&self) -> bool {
        self.original.is_some()
    }
    pub fn mmdb_destination(&self) -> &Path {
        &self.target_mmdb
    }
    pub fn commit(&mut self) -> Result<()> {
        use std::io::Write;
        let r = &mut self.report;
        let target = &r.config_path;
        if self.dry_run || r.wrote || snapshot(target)? != self.original {
            bail!("预览不可提交、已提交或配置已变化，请重新初始化");
        }
        let dir = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if let Some(bytes) = &self.original {
            let mut name = target.as_os_str().to_owned();
            name.push(".bak");
            let backup = PathBuf::from(name);
            if backup.try_exists()? {
                if std::fs::read(&backup)? != *bytes {
                    bail!("已有不同的 .bak，请先单独保存原备份");
                }
            } else {
                let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
                tmp.write_all(bytes)?;
                tmp.persist_noclobber(&backup)?;
                restrict_private_file(&backup);
            }
        }
        let sub_abs = &r.subscription;
        if !sub_abs.exists() {
            let seed = json!({
                "proxies": [{
                    "name": "INIT01-socks5-seed",
                    "type": "socks5",
                    "server": "127.0.0.1",
                    "port": 1
                }],
                "proxy-groups": [],
                "rules": ["MATCH,DIRECT"]
            });
            dump_yaml(sub_abs, &seed)
                .with_context(|| format!("写入种子订阅失败：{}", sub_abs.display()))?;
        }

        if let Some(src) = &r.mmdb {
            let dest = &self.target_mmdb;
            if !same_existing_file(src, dest) {
                let dir = dest.parent().context("无效数据库目录")?;
                std::fs::create_dir_all(dir)?;
                let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
                std::io::copy(&mut std::fs::File::open(src)?, &mut tmp)?;
                CountryDb::open(tmp.path())?;
                tmp.persist(dest)?;
                r.mmdb = Some(dest.clone());
            }
        }
        if self.original.is_some() {
            if snapshot(target)? != self.original {
                bail!("配置已变化，请重新初始化");
            }
            dump_yaml(target, &self.settings)?;
        } else {
            std::fs::create_dir_all(dir)?;
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            tmp.write_all(crate::util::yaml_text(&self.settings)?.as_bytes())?;
            tmp.flush()?;
            tmp.persist_noclobber(target)?;
        }
        restrict_private_file(target);
        r.wrote = true;
        Ok(())
    }
}

pub fn prepare(
    root: &Path,
    config_target: Option<&Path>,
    args: &InitArgs,
    env: &ProbeEnv,
) -> Result<InitPlan> {
    let target_cfg = config_target
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("CNODES_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| root.join("config").join("settings.yaml"));

    let original = snapshot(&target_cfg)?;
    if original.is_some() && !args.force && !args.dry_run {
        bail!(
            "配置文件已存在：{}（如需预览请加 --dry-run，覆盖并备份原文件请加 --force）",
            target_cfg.display()
        );
    }

    let mut data = config::defaults();
    let mut warnings = Vec::new();

    // 若原配置已存在且含合法 phone.token，则保留以防手机已绑定订阅失效；否则生成新令牌。
    let existing_token = original
        .as_deref()
        .and_then(|bytes| serde_yaml_ng::from_slice::<Value>(bytes).ok())
        .and_then(|v| {
            v.get("phone")?
                .get("token")?
                .as_str()
                .map(str::trim)
                .map(str::to_string)
        })
        .filter(|tok| !tok.is_empty() && validate_phone_token(tok).is_ok());

    let phone_token = match existing_token {
        Some(tok) => tok,
        None => random_hex_token(16)?,
    };
    let phone_token_len = phone_token.len();
    data["phone"]["token"] = Value::String(phone_token);
    // 明确保持 temp_core.secret 为空，使每次启动临时内核都使用随机一次性密钥。
    data["temp_core"]["secret"] = Value::String(String::new());

    // 1. 探测 clash.exe
    let clash_exe = detect_clash_exe(root, args, env, &mut warnings)?;
    if let Some(ref exe) = clash_exe {
        data["clash"]["exe"] = Value::String(exe.to_string_lossy().to_string());
    } else {
        warnings.push("未在本机自动探测到 verge-mihomo / mihomo 可执行文件，请在 settings.yaml 中确认 clash.exe".to_string());
    }

    // 2. 探测 Clash 数据目录
    let clash_dir = detect_clash_dir(args, clash_exe.as_deref(), env)?;
    if clash_dir.is_none() {
        warnings.push(
            "未在本机探测到 Clash Verge / Mihomo Party 数据目录，请手动填写 clash.* 路径"
                .to_string(),
        );
    }

    // 3. 只读提取 Clash Verge 参数
    let mut extracted_runtime: Option<PathBuf> = None;
    let mut extracted_profile: Option<PathBuf> = None;
    let mut secret_set = false;
    let mut found_mixed_port = false;

    if let Some(ref dir) = clash_dir {
        let runtime_path = dir.join("clash-verge.yaml");
        if runtime_path.is_file() {
            match load_yaml(&runtime_path) {
                Ok(runtime_yaml) if runtime_yaml.is_object() => {
                    data["clash"]["runtime"] =
                        Value::String(runtime_path.to_string_lossy().to_string());
                    extracted_runtime = Some(runtime_path.clone());

                    if let Some(raw_ctrl) = runtime_yaml
                        .get("external-controller")
                        .and_then(Value::as_str)
                    {
                        if let Some(normalized) = normalize_controller(raw_ctrl) {
                            data["clash"]["controller"] = Value::String(normalized);
                        }
                    }
                    if let Some(sec) = runtime_yaml.get("secret").and_then(Value::as_str) {
                        let trimmed = sec.trim();
                        if !trimmed.is_empty() {
                            data["clash"]["secret"] = Value::String(trimmed.to_string());
                            secret_set = true;
                        }
                    }
                    if let Some(port) = runtime_yaml
                        .get("mixed-port")
                        .and_then(Value::as_i64)
                        .filter(|p| (1..=65535).contains(p))
                    {
                        data["network"]["proxy"] =
                            Value::String(format!("http://127.0.0.1:{port}"));
                        found_mixed_port = true;
                    }
                }
                Ok(_) => warnings.push(format!(
                    "忽略格式异常的 runtime 配置：{}",
                    runtime_path.display()
                )),
                Err(err) => warnings.push(format!("读取 {} 失败：{err}", runtime_path.display())),
            }
        }

        let verge_path = dir.join("verge.yaml");
        if verge_path.is_file() {
            if let Ok(verge_yaml) = load_yaml(&verge_path) {
                if !found_mixed_port {
                    if let Some(port) = verge_yaml
                        .get("verge_mixed_port")
                        .and_then(Value::as_i64)
                        .filter(|p| (1..=65535).contains(p))
                    {
                        data["network"]["proxy"] =
                            Value::String(format!("http://127.0.0.1:{port}"));
                    }
                }
                if let Some(tun) = verge_yaml.get("enable_tun_mode").and_then(Value::as_bool) {
                    data["clash"]["tun"] = Value::Bool(tun);
                }
            }
        }

        let profiles_path = dir.join("profiles.yaml");
        if profiles_path.is_file() {
            if let Ok(profiles_yaml) = load_yaml(&profiles_path) {
                match resolve_active_profile(dir, &profiles_yaml, extracted_runtime.as_deref()) {
                    ProfileMatch::Local(path) => {
                        data["clash"]["profile"] =
                            Value::String(path.to_string_lossy().to_string());
                        extracted_profile = Some(path);
                    }
                    ProfileMatch::Remote(name) => {
                        warnings.push(format!(
                            "当前 Clash Verge 激活的是远程订阅（{name}）；为防覆盖外部机场订阅，clash.profile 保持为空。如需电脑端自动下发，请在 Clash Verge 新建 Local Profile 后填入"
                        ));
                    }
                    ProfileMatch::None => {}
                }
            }
        }

        // 若未发现 clash-verge.yaml，则尝试只读提取独立 mihomo / Mihomo Party 的 config.yaml 参数。
        let standalone_path = dir.join("config.yaml");
        if extracted_runtime.is_none() && standalone_path.is_file() {
            match load_yaml(&standalone_path) {
                Ok(standalone_yaml) if standalone_yaml.is_object() => {
                    if let Some(raw_ctrl) = standalone_yaml
                        .get("external-controller")
                        .and_then(Value::as_str)
                    {
                        if let Some(normalized) = normalize_controller(raw_ctrl) {
                            data["clash"]["controller"] = Value::String(normalized);
                        }
                    }
                    if let Some(sec) = standalone_yaml.get("secret").and_then(Value::as_str) {
                        let trimmed = sec.trim();
                        if !trimmed.is_empty() {
                            data["clash"]["secret"] = Value::String(trimmed.to_string());
                            secret_set = true;
                        }
                    }
                    if !found_mixed_port {
                        if let Some(port) = standalone_yaml
                            .get("mixed-port")
                            .and_then(Value::as_i64)
                            .filter(|p| (1..=65535).contains(p))
                        {
                            data["network"]["proxy"] =
                                Value::String(format!("http://127.0.0.1:{port}"));
                        }
                    }
                    if let Some(tun) = standalone_yaml
                        .get("tun")
                        .and_then(Value::as_object)
                        .and_then(|t| t.get("enable"))
                        .and_then(Value::as_bool)
                    {
                        data["clash"]["tun"] = Value::Bool(tun);
                    }
                    warnings.push(format!(
                        "已从独立 mihomo 配置 {} 只读提取控制器参数；未绑定 clash.runtime / clash.profile（如需电脑端自动下发请手动配置）",
                        standalone_path.display()
                    ));
                }
                Ok(_) => warnings.push(format!(
                    "忽略格式异常的独立 mihomo 配置：{}",
                    standalone_path.display()
                )),
                Err(err) => {
                    warnings.push(format!("读取 {} 失败：{err}", standalone_path.display()))
                }
            }
        }
    }

    // 4. 设置电脑端种子订阅（不覆盖已有文件）
    let sub_rel = PathBuf::from("data").join("pc-subscription.yaml");
    let sub_abs = root.join(&sub_rel);
    data["clash"]["subscription"] = Value::String("data/pc-subscription.yaml".to_string());
    // 5. 探测并校验 Country.mmdb
    let target_mmdb = root.join("coretest").join("Country.mmdb");
    let resolved_mmdb = prepare_mmdb(
        args,
        clash_exe.as_deref(),
        clash_dir.as_deref(),
        env,
        &target_mmdb,
        &mut warnings,
    )?;

    // 6. 检查控制器端口与 temp_core / phone 端口是否冲突并自动避让
    avoid_port_collisions(&mut data);

    // 7. 最终配置校验
    let typed = crate::schema::Settings::from_json_merged(data)?;
    let cfg = config::checked(typed.clone(), Some(target_cfg.clone()), root.to_path_buf())
        .context("生成的配置未通过合法性校验")?;
    let controller = cfg.get_str("clash.controller", "http://127.0.0.1:9097");
    Ok(InitPlan {
        original,
        settings: serde_json::to_value(typed)?,
        target_mmdb,
        dry_run: args.dry_run,
        report: InitReport {
            config_path: target_cfg,
            wrote: false,
            clash_exe,
            clash_dir,
            controller,
            secret_set,
            profile: extracted_profile,
            runtime: extracted_runtime,
            subscription: sub_abs,
            mmdb: resolved_mmdb,
            phone_token_len,
            warnings,
        },
    })
}

fn detect_clash_exe(
    root: &Path,
    args: &InitArgs,
    env: &ProbeEnv,
    warnings: &mut Vec<String>,
) -> Result<Option<PathBuf>> {
    if let Some(ref explicit) = args.mihomo {
        if explicit.is_dir() {
            bail!(
                "指定的内核路径是目录而非可执行文件：{}（请指向 mihomo / verge-mihomo 文件）",
                explicit.display()
            );
        }
        if !explicit.is_file() {
            bail!("指定的内核文件不存在：{}", explicit.display());
        }
        #[cfg(unix)]
        if !crate::core::is_executable_file(explicit) {
            warnings.push(format!(
                "指定的内核文件缺少可执行权限，维护前请执行：chmod +x \"{}\"",
                explicit.display()
            ));
        }
        return Ok(Some(explicit.clone()));
    }

    let mut candidates = env.exe_candidates.clone();
    for base in [root.join("coretest"), root.to_path_buf()] {
        for bin in ["verge-mihomo.exe", "mihomo.exe", "verge-mihomo", "mihomo"] {
            candidates.push(base.join(bin));
        }
    }

    let mut non_exec_fallback: Option<PathBuf> = None;
    for path in candidates {
        if crate::core::is_executable_file(&path) {
            return Ok(Some(path));
        }
        if non_exec_fallback.is_none() && path.is_file() {
            non_exec_fallback = Some(path);
        }
    }
    if let Some(path) = non_exec_fallback {
        warnings.push(format!(
            "探测到内核文件 {} 但缺少可执行权限，维护前请执行：chmod +x \"{}\"",
            path.display(),
            path.display()
        ));
        return Ok(Some(path));
    }
    Ok(None)
}

fn detect_clash_dir(
    args: &InitArgs,
    clash_exe: Option<&Path>,
    env: &ProbeEnv,
) -> Result<Option<PathBuf>> {
    if let Some(ref explicit) = args.clash_dir {
        if !explicit.is_dir() {
            bail!(
                "指定的 Clash 数据目录不存在或不是目录：{}",
                explicit.display()
            );
        }
        return Ok(Some(explicit.clone()));
    }
    let mut candidates = Vec::new();
    if let Some(exe_dir) = clash_exe.and_then(|p| p.parent()) {
        candidates.push(exe_dir.join(".config").join("clash-verge"));
        candidates.push(exe_dir.join("data"));
    }
    candidates.extend(env.clash_dir_candidates.iter().cloned());

    if let Some(found) = candidates.iter().find(|dir| {
        dir.is_dir()
            && ["clash-verge.yaml", "verge.yaml", "profiles.yaml"]
                .iter()
                .any(|f| dir.join(f).is_file())
    }) {
        return Ok(Some(found.clone()));
    }
    Ok(candidates
        .into_iter()
        .find(|dir| dir.is_dir() && dir.join("config.yaml").is_file()))
}

enum ProfileMatch {
    Local(PathBuf),
    Remote(String),
    None,
}

fn resolve_active_profile(
    clash_dir: &Path,
    profiles_yaml: &Value,
    runtime_path: Option<&Path>,
) -> ProfileMatch {
    let current_uid = match profiles_yaml.get("current") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(Value::Array(arr)) => arr
            .first()
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_default(),
        _ => String::new(),
    };
    if current_uid.is_empty() {
        return ProfileMatch::None;
    }
    let Some(items) = profiles_yaml.get("items").and_then(Value::as_array) else {
        return ProfileMatch::None;
    };
    for item in items {
        let uid = item.get("uid").and_then(Value::as_str).unwrap_or("");
        if uid != current_uid {
            continue;
        }
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(uid)
            .to_string();
        if kind.eq_ignore_ascii_case("remote") {
            return ProfileMatch::Remote(name);
        }
        if kind.eq_ignore_ascii_case("local") {
            if let Some(file) = item.get("file").and_then(Value::as_str) {
                for candidate in [clash_dir.join("profiles").join(file), clash_dir.join(file)] {
                    if candidate.is_file() && runtime_path != Some(candidate.as_path()) {
                        return ProfileMatch::Local(candidate);
                    }
                }
            }
        }
        break;
    }
    ProfileMatch::None
}

fn same_existing_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn restrict_private_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn prepare_mmdb(
    args: &InitArgs,
    clash_exe: Option<&Path>,
    clash_dir: Option<&Path>,
    env: &ProbeEnv,
    target_mmdb: &Path,
    warnings: &mut Vec<String>,
) -> Result<Option<PathBuf>> {
    if let Some(ref explicit) = args.mmdb {
        if explicit.is_dir() {
            bail!(
                "指定的 Country.mmdb 路径是目录而非文件：{}",
                explicit.display()
            );
        }
        if !explicit.exists() {
            bail!("指定的 Country.mmdb 文件不存在：{}", explicit.display());
        }
        CountryDb::open(explicit).with_context(|| {
            format!(
                "指定的 Country.mmdb 格式无效或已损坏（可能为空文件或下载失败的网页）：{}",
                explicit.display()
            )
        })?;
        return Ok(Some(explicit.clone()));
    }

    let mut target_corrupted = false;
    if target_mmdb.is_file() {
        if CountryDb::open(target_mmdb).is_ok() {
            return Ok(Some(target_mmdb.to_path_buf()));
        }
        target_corrupted = true;
    }

    let mut candidates = Vec::new();
    if let Some(dir) = clash_dir {
        candidates.push(dir.join("Country.mmdb"));
    }
    if let Some(exe_dir) = clash_exe.and_then(|p| p.parent()) {
        candidates.push(exe_dir.join("Country.mmdb"));
        candidates.push(exe_dir.join("resources").join("Country.mmdb"));
        if let Some(parent) = exe_dir.parent() {
            candidates.push(parent.join("Resources").join("Country.mmdb"));
        }
    }
    candidates.extend(env.mmdb_candidates.iter().cloned());

    for cand in candidates {
        if cand.is_file() && CountryDb::open(&cand).is_ok() {
            if target_corrupted {
                warnings.push(format!(
                    "已有 {} 格式无效或已损坏，写入时将使用 {} 替换",
                    target_mmdb.display(),
                    cand.display()
                ));
            }
            return Ok(Some(cand));
        }
    }

    if target_corrupted {
        warnings.push(format!(
            "已有 {} 格式无效或已损坏（可能为空文件或下载损坏），请替换为合法 MaxMind Country.mmdb 后重新运行 `cnodes init --mmdb <路径>`",
            target_mmdb.display()
        ));
    } else {
        warnings.push(format!(
            "未探测到合法的 Country.mmdb，请手动放置到 {}（或之后运行 `cnodes init --mmdb <路径>`）",
            target_mmdb.display()
        ));
    }
    Ok(None)
}

fn normalize_controller(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if let Some(port) = trimmed.strip_prefix(':') {
        format!("http://127.0.0.1:{port}")
    } else {
        format!("http://{trimmed}")
    };
    let mut parsed = url::Url::parse(&with_scheme).ok()?;
    let port = parsed.port_or_known_default()?;
    if matches!(parsed.host_str(), Some("0.0.0.0" | "::" | "[::]" | "")) {
        let _ = parsed.set_host(Some("127.0.0.1"));
    }
    let _ = parsed.set_port(Some(port));
    Some(parsed.to_string().trim_end_matches('/').to_string())
}

fn avoid_port_collisions(data: &mut Value) {
    let ctrl_port = data["clash"]["controller"]
        .as_str()
        .and_then(|s| url::Url::parse(s).ok())
        .filter(|u| matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))
        .and_then(|u| u.port_or_known_default())
        .map(i64::from);
    let phone_port = data["phone"]["port"].as_i64().unwrap_or(59192);

    let mut temp_port = data["temp_core"]["port"].as_i64().unwrap_or(9099);
    let mut temp_mixed = data["temp_core"]["mixed_port"].as_i64().unwrap_or(7893);

    while Some(temp_port) == ctrl_port || temp_port == phone_port || temp_port == temp_mixed {
        temp_port = if temp_port >= 65535 {
            10099
        } else {
            temp_port + 1
        };
    }
    while Some(temp_mixed) == ctrl_port || temp_mixed == phone_port || temp_mixed == temp_port {
        temp_mixed = if temp_mixed >= 65535 {
            17893
        } else {
            temp_mixed + 1
        };
    }
    data["temp_core"]["port"] = json!(temp_port);
    data["temp_core"]["mixed_port"] = json!(temp_mixed);
}

#[allow(clippy::too_many_arguments)]
fn print_summary(
    target_cfg: &Path,
    wrote: bool,
    clash_exe: Option<&Path>,
    clash_dir: Option<&Path>,
    controller: &str,
    secret_set: bool,
    profile: Option<&Path>,
    runtime: Option<&Path>,
    subscription: &Path,
    mmdb: Option<&Path>,
    phone_token_len: usize,
    warnings: &[String],
) {
    log("== cnodes init 环境探测结果 ==");
    log(format!(
        "  [{}] 配置文件：{}{}",
        if wrote { "OK" } else { "PREVIEW" },
        target_cfg.display(),
        if wrote {
            "（已写入）"
        } else {
            "（dry-run 未写入）"
        }
    ));
    log(format!(
        "  [{}] clash.exe：{}",
        if clash_exe.is_some() { "OK" } else { "WARN" },
        clash_exe
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "未探测到".to_string())
    ));
    log(format!(
        "  [{}] Clash 数据目录：{}",
        if clash_dir.is_some() { "OK" } else { "WARN" },
        clash_dir
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "未探测到".to_string())
    ));
    log(format!("  [OK] clash.controller：{controller}"));
    log(format!(
        "  [{}] clash.secret：{}",
        if secret_set { "OK" } else { "INFO" },
        if secret_set {
            "已从本地配置提取（已脱敏）"
        } else {
            "空"
        }
    ));
    log(format!(
        "  [{}] clash.profile：{}",
        if profile.is_some() { "OK" } else { "INFO" },
        profile
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "未绑定（仅影响 --apply 下发）".to_string())
    ));
    log(format!(
        "  [{}] clash.runtime：{}",
        if runtime.is_some() { "OK" } else { "INFO" },
        runtime
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "未探测到".to_string())
    ));
    log(format!(
        "  [OK] clash.subscription：{}",
        subscription.display()
    ));
    log(format!(
        "  [{}] Country.mmdb：{}",
        if mmdb.is_some() { "OK" } else { "WARN" },
        mmdb.map(|p| p.display().to_string())
            .unwrap_or_else(|| "未就绪".to_string())
    ));
    log(format!(
        "  [OK] phone.token：已启用（{phone_token_len} 位随机令牌，已脱敏）"
    ));
    log("  [OK] temp_core.secret：留空（每次启动临时内核动态生成随机一次性密钥）");
    for w in warnings {
        log(format!("  [WARN] {w}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_synthetic_mmdb(path: &Path) {
        std::fs::write(path, crate::mmdb::testing::minimal_database()).unwrap();
    }

    #[test]
    fn init_detects_local_profile_avoids_port_collision_and_respects_dry_run() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();

        let fake_exe = tmp.path().join("verge-mihomo.exe");
        std::fs::write(&fake_exe, b"stub").unwrap();
        let clash_dir = tmp.path().join("clash-verge");
        std::fs::create_dir_all(clash_dir.join("profiles")).unwrap();
        std::fs::write(
            clash_dir.join("clash-verge.yaml"),
            "external-controller: ':9099'\nsecret: super-secret-should-not-leak\nmixed-port: 7897\n",
        )
        .unwrap();
        std::fs::write(clash_dir.join("verge.yaml"), "enable_tun_mode: false\n").unwrap();
        std::fs::write(
            clash_dir.join("profiles.yaml"),
            "current: loc1\nitems:\n  - uid: loc1\n    type: local\n    name: MyLocal\n    file: loc1.yaml\n",
        )
        .unwrap();
        std::fs::write(clash_dir.join("profiles/loc1.yaml"), "proxies: []\n").unwrap();
        write_synthetic_mmdb(&clash_dir.join("Country.mmdb"));

        let env = ProbeEnv {
            exe_candidates: vec![fake_exe.clone()],
            clash_dir_candidates: vec![clash_dir.clone()],
            mmdb_candidates: vec![],
        };

        // 1. dry-run 不写入任何文件
        let dry_report = run_with_env(
            &root,
            None,
            &InitArgs {
                dry_run: true,
                ..Default::default()
            },
            &env,
        )
        .unwrap();
        assert!(!dry_report.wrote);
        assert!(!root.join("config/settings.yaml").exists());
        assert!(!root.join("coretest/Country.mmdb").exists());
        assert!(!root.join("data/pc-subscription.yaml").exists());
        assert_eq!(dry_report.controller, "http://127.0.0.1:9099");
        assert!(dry_report.secret_set);
        assert_eq!(
            dry_report.profile.as_deref(),
            Some(clash_dir.join("profiles/loc1.yaml").as_path())
        );

        // 2. 实际写入
        let report = run_with_env(&root, None, &InitArgs::default(), &env).unwrap();
        assert!(report.wrote);
        assert!(root.join("config/settings.yaml").is_file());
        assert!(root.join("coretest/Country.mmdb").is_file());
        assert!(root.join("data/pc-subscription.yaml").is_file());

        let loaded = config::load(Some(&root.join("config/settings.yaml"))).unwrap();
        assert_ne!(loaded.get_i64("temp_core.port", 9099), 9099);
        assert!(!loaded.get_bool("clash.tun", true));
        assert_eq!(loaded.get_str("temp_core.secret", "x"), "");
        assert_eq!(loaded.get_str("phone.token", "").len(), 32);
    }

    #[test]
    fn init_skips_remote_profile_safely() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();

        let clash_dir = tmp.path().join("clash-verge");
        std::fs::create_dir_all(&clash_dir).unwrap();
        std::fs::write(
            clash_dir.join("profiles.yaml"),
            "current: rem1\nitems:\n  - uid: rem1\n    type: remote\n    name: AirportSub\n    file: rem1.yaml\n",
        )
        .unwrap();

        let env = ProbeEnv {
            exe_candidates: vec![],
            clash_dir_candidates: vec![clash_dir],
            mmdb_candidates: vec![],
        };

        let report = run_with_env(
            &root,
            None,
            &InitArgs {
                dry_run: true,
                ..Default::default()
            },
            &env,
        )
        .unwrap();
        assert!(report.profile.is_none());
        assert!(report.warnings.iter().any(|w| w.contains("AirportSub")));
    }

    #[test]
    fn same_existing_file_detects_equivalent_paths_without_truncating() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("Country.mmdb");
        std::fs::write(&file, b"mmdb-bytes").unwrap();
        let nested = tmp.path().join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        let equiv = nested.join("..").join("Country.mmdb");
        assert!(same_existing_file(&file, &equiv));
        assert_eq!(std::fs::read(&file).unwrap(), b"mmdb-bytes");
    }

    #[test]
    fn init_detects_standalone_mihomo_config_yaml_without_binding_runtime() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();

        let mihomo_dir = tmp.path().join("mihomo");
        std::fs::create_dir_all(&mihomo_dir).unwrap();
        std::fs::write(
            mihomo_dir.join("config.yaml"),
            "external-controller: '127.0.0.1:9090'\nsecret: standalone-secret-123\nmixed-port: 7890\ntun:\n  enable: false\n",
        )
        .unwrap();

        let env = ProbeEnv {
            exe_candidates: vec![],
            clash_dir_candidates: vec![mihomo_dir.clone()],
            mmdb_candidates: vec![],
        };

        let report = run_with_env(
            &root,
            None,
            &InitArgs {
                dry_run: true,
                ..Default::default()
            },
            &env,
        )
        .unwrap();
        assert_eq!(report.clash_dir.as_deref(), Some(mihomo_dir.as_path()));
        assert_eq!(report.controller, "http://127.0.0.1:9090");
        assert!(report.secret_set);
        assert!(report.runtime.is_none());
        assert!(report.profile.is_none());
        assert!(report
            .warnings
            .iter()
            .any(|w| w.contains("独立 mihomo 配置") && !w.contains("standalone-secret-123")));

        let plan = prepare(&root, None, &InitArgs::default(), &env).unwrap();
        assert_eq!(plan.settings["network"]["proxy"], "http://127.0.0.1:7890");
        assert_eq!(plan.settings["clash"]["tun"], false);
        assert_eq!(plan.settings["clash"]["runtime"], "");
        assert_eq!(plan.settings["clash"]["profile"], "");
    }

    #[test]
    fn init_reports_corrupted_existing_mmdb_and_rejects_dir_flags() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(root.join("coretest")).unwrap();
        let target_mmdb = root.join("coretest/Country.mmdb");
        std::fs::write(&target_mmdb, b"<html>404 not found</html>").unwrap();

        // 1) 无合法候选时，明确告警已有文件损坏
        let no_cand = prepare(&root, None, &InitArgs::default(), &ProbeEnv::default()).unwrap();
        assert!(no_cand.report().mmdb.is_none());
        assert!(no_cand
            .report()
            .warnings
            .iter()
            .any(|w| w.contains("格式无效或已损坏")));

        // 2) 存在合法候选时，计划替换并提示
        let good_mmdb = tmp.path().join("good.mmdb");
        write_synthetic_mmdb(&good_mmdb);
        let env = ProbeEnv {
            mmdb_candidates: vec![good_mmdb.clone()],
            ..Default::default()
        };
        let with_cand = prepare(&root, None, &InitArgs::default(), &env).unwrap();
        assert_eq!(
            with_cand.report().mmdb.as_deref(),
            Some(good_mmdb.as_path())
        );
        assert!(with_cand
            .report()
            .warnings
            .iter()
            .any(|w| w.contains("格式无效或已损坏") && w.contains("替换")));

        // 3) 显式 --mihomo <dir> 与 --mmdb <dir> 均报错指出是目录
        let some_dir = tmp.path().join("a-dir");
        std::fs::create_dir_all(&some_dir).unwrap();
        let exe_err = prepare(
            &root,
            None,
            &InitArgs {
                mihomo: Some(some_dir.clone()),
                ..Default::default()
            },
            &ProbeEnv::default(),
        )
        .err()
        .expect("目录应被拒绝");
        assert!(exe_err.to_string().contains("是目录"), "{exe_err}");

        let mmdb_err = prepare(
            &root,
            None,
            &InitArgs {
                mmdb: Some(some_dir),
                ..Default::default()
            },
            &ProbeEnv::default(),
        )
        .err()
        .expect("目录应被拒绝");
        assert!(mmdb_err.to_string().contains("是目录"), "{mmdb_err}");
    }

    #[cfg(unix)]
    #[test]
    fn init_prefers_executable_candidate_and_warns_non_executable() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();

        let non_exec = tmp.path().join("mihomo-nonexec");
        let exec = tmp.path().join("mihomo-exec");
        std::fs::write(&non_exec, b"#!/bin/sh\n").unwrap();
        std::fs::write(&exec, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();

        let prefer = prepare(
            &root,
            None,
            &InitArgs::default(),
            &ProbeEnv {
                exe_candidates: vec![non_exec.clone(), exec.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(prefer.report().clash_exe.as_deref(), Some(exec.as_path()));
        assert!(!prefer
            .report()
            .warnings
            .iter()
            .any(|w| w.contains("chmod +x")));

        let only_non_exec = prepare(
            &root,
            None,
            &InitArgs::default(),
            &ProbeEnv {
                exe_candidates: vec![non_exec.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            only_non_exec.report().clash_exe.as_deref(),
            Some(non_exec.as_path())
        );
        assert!(only_non_exec
            .report()
            .warnings
            .iter()
            .any(|w| w.contains("chmod +x")));
    }
}
