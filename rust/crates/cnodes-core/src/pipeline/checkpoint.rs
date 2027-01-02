use super::*;
use ring::digest::{digest, Context as Digest, SHA256};
use std::{fs, io::Read};
pub(super) const VERSION: u32 = 2;
#[derive(Serialize, Deserialize)]
pub(super) struct Checkpoint {
    pub(super) version: u32,
    #[serde(default)]
    pub(super) throughput: bool,
    pub(super) mode: Mode,
    pub(super) preview: bool,
    pub(super) apply: bool,
    pub(super) source: std::path::PathBuf,
    pub(super) scanned: bool,
    pub(super) fingerprint: String,
    pub(super) created: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) bypass: Option<String>,
}
impl Checkpoint {
    pub(super) fn load(run: &Run) -> Result<Self> {
        let raw: serde_json::Value = serde_json::from_slice(
            &fs::read(run.file("checkpoint.json")).context("缺少可用检查点")?,
        )
        .context("检查点损坏，请重新 maintain")?;
        if raw["version"] != VERSION {
            bail!("旧版或未知检查点格式，请重新 maintain")
        }
        serde_json::from_value(raw).context("检查点字段损坏，请重新 maintain")
    }
    fn fingerprint(&self, cfg: &Config, run: &Run) -> Result<String> {
        let mut hash = Digest::new(&SHA256);
        let mut config = cfg.data.clone();
        config.sort_all_objects();
        let options = serde_json::to_vec(&(
            VERSION,
            self.mode,
            self.preview,
            self.apply,
            self.throughput,
            self.scanned,
            self.created,
            config,
        ))?;
        hash.update(digest(&SHA256, &options).as_ref());
        let mut paths = vec![
            self.source.clone(),
            run.file("sources.txt"),
            run.file("pool.json"),
            run.file("pool-stats.json"),
            run.file("new.json"),
            cfg.path("clash.subscription", None)?,
            crate::core::resolve_exe_file(cfg).context("检查点输入不可读：未找到 clash.exe")?,
            std::env::current_exe()?,
        ];
        if self.scanned {
            paths.push(run.file("scan.json"));
        }
        let mut buffer = vec![0; 65536];
        let base = cfg.path("paths.data", None)?.join("pools/base.json");
        let files = paths
            .into_iter()
            .map(|path| (path, false))
            .chain(std::iter::once((base, true)));
        for (path, optional) in files {
            hash.update(digest(&SHA256, &serde_json::to_vec(&path)?).as_ref());
            let mut file = match fs::File::open(&path) {
                Ok(f) => f,
                Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => {
                    hash.update(&[0]);
                    continue;
                }
                Err(e) => return Err(e).context("检查点输入不可读"),
            };
            hash.update(&[1]);
            let mut content = Digest::new(&SHA256);
            loop {
                let bytes = file.read(&mut buffer)?;
                if bytes == 0 {
                    break;
                }
                content.update(&buffer[..bytes]);
            }
            hash.update(content.finish().as_ref());
        }
        Ok(hash
            .finish()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }
    pub(super) fn save(&mut self, cfg: &Config, run: &Run) -> Result<()> {
        self.fingerprint = self.fingerprint(cfg, run)?;
        util::write_json(&run.file("checkpoint.json"), self)?;
        Ok(())
    }
    pub(super) fn valid(&self, cfg: &Config, run: &Run) -> Result<()> {
        if !(0..=3600).contains(&(jiff::Timestamp::now().as_second() - self.created)) {
            bail!("检查点已过期，请重新 maintain")
        }
        if self.fingerprint(cfg, run)? != self.fingerprint {
            bail!("检查点输入变化，请重新 maintain")
        }
        Ok(())
    }
}
