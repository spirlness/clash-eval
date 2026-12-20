//! Real local core, fake workstation. These tests never load personal settings.
use super::*;
use std::sync::atomic::AtomicU32;

struct FakeStation(AtomicBool);

impl Station for FakeStation {
    fn port(&self) -> u16 {
        0
    }
    fn original(&self) -> bool {
        true
    }
    fn tun(&self) -> Result<bool> {
        Ok(self.0.load(Ordering::SeqCst))
    }
    fn set_tun(&self, on: bool) -> Result<()> {
        self.0.store(on, Ordering::SeqCst);
        Ok(())
    }
}

fn exercise(remove_journal: bool) -> Result<()> {
    let exe =
        PathBuf::from(std::env::var_os("CNODES_TEST_MIHOMO").context("set CNODES_TEST_MIHOMO")?);
    let db = PathBuf::from(
        std::env::var_os("CNODES_TEST_COUNTRY_MMDB").context("set CNODES_TEST_COUNTRY_MMDB")?,
    );
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path();
    let station = FakeStation(AtomicBool::new(true));
    let mut cfg = json!({"clash":{}});
    let pid = AtomicU32::new(0);
    let result = with_sandbox(folder, &mut cfg, &station, &exe, &db, |router, cfg| {
        pid.store(router.pid, Ordering::SeqCst);
        let url = cfg["clash"]["controller"].as_str().unwrap();
        let port = url.strip_prefix("http://127.0.0.1:").unwrap().parse()?;
        let client = Controller::new(port, cfg["clash"]["secret"].as_str().unwrap().to_owned())?;
        let patch = |v: bool| -> Result<u16> {
            Ok(client
                .request(
                    "PATCH",
                    "/configs",
                    serde_json::to_vec(&json!({"tun":{"enable":v}}))?,
                )?
                .0)
        };
        if !remove_journal {
            let wrong = Controller::new(port, "wrong".to_owned())?;
            assert_eq!(wrong.request("GET", "/configs", vec![])?.0, 401);
            router.begin(true)?;
            assert_eq!(patch(false)?, 403);
            fs::write(&router.journal, "{}")?;
            assert_eq!(
                client
                    .request("PUT", "/configs?force=true", b"{}".to_vec())?
                    .0,
                403
            );
            assert_eq!(
                client
                    .request("PATCH", "/configs", br#"{"mode":"global"}"#.to_vec())?
                    .0,
                403
            );
            assert_eq!(patch(true)?, 403);
            assert_eq!(patch(false)?, 204);
            assert!(!station.tun()?);
            assert_eq!(patch(false)?, 403);
            assert_eq!(patch(true)?, 204);
            assert_eq!(patch(false)?, 403);
            assert!(client.tun()?);
            fs::remove_file(&router.journal)?;
            assert!(!client.tun()?);
            assert!(station.tun()?);
            assert!(router.finished()?);
        }
        router.begin(false)?;
        fs::write(&router.journal, "{}")?;
        assert_eq!(patch(false)?, 204);
        assert!(!station.tun()?);
        assert!(!router.finished()?);
        if remove_journal {
            fs::remove_file(&router.journal)?;
            anyhow::bail!("simulated child failure");
        }
        Ok(())
    });
    if remove_journal {
        assert_eq!(result.unwrap_err().to_string(), "simulated child failure");
    } else {
        result?;
    }
    assert!(station.tun()?);
    let pid = pid.load(Ordering::SeqCst);
    assert_ne!(pid, 0);
    assert!(super::super::process::tree_rss(pid, pid).is_err());
    Ok(())
}

#[test]
#[ignore = "requires an isolated local mihomo and Country.mmdb"]
fn routing_and_emergency_restore() -> Result<()> {
    exercise(false)
}

#[test]
#[ignore = "requires an isolated local mihomo and Country.mmdb"]
fn emergency_restore_without_journal() -> Result<()> {
    exercise(true)
}
