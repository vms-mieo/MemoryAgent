use std::path::PathBuf;

use super::common::backup_file;
use super::common::HostStatus;
use super::common::InstallReport;
use super::common::Target;
use crate::Host;

const EXTENSION_FILE: &str = "agent-memory.ts";
const EXTENSION_TEMPLATE: &str = include_str!("../../../../integrations/pi/agent-memory.ts");

fn extension_path(host: Host, target: &Target) -> PathBuf {
    target
        .home
        .join(format!(".{}", host.as_str()))
        .join("agent")
        .join("extensions")
        .join(EXTENSION_FILE)
}

fn render(host: Host, target: &Target) -> String {
    let literal = |text: &str| serde_json::json!(text).to_string();
    EXTENSION_TEMPLATE
        .replacen("__LAM_BIN__", &literal(&target.binary.to_string_lossy()), 1)
        .replacen(
            "__LAM_DATA_HOME__",
            &literal(&target.data_home.to_string_lossy()),
            1,
        )
        .replacen("__LAM_HOST__", &literal(host.as_str()), 1)
}

fn report(host: Host) -> InstallReport {
    InstallReport {
        host: host.as_str(),
        files_written: Vec::new(),
        backups: Vec::new(),
        changed: false,
    }
}

pub fn install_pi(host: Host, target: &Target) -> Result<InstallReport, lam_core::LamError> {
    let path = extension_path(host, target);
    let wanted = render(host, target);
    if std::fs::read_to_string(&path).is_ok_and(|current| current == wanted) {
        return Ok(report(host));
    }
    let backups = backup_file(&path)?.into_iter().collect();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| lam_core::LamError::io(e.to_string()))?;
    }
    std::fs::write(&path, wanted).map_err(|e| lam_core::LamError::io(e.to_string()))?;
    Ok(InstallReport {
        files_written: vec![path],
        backups,
        changed: true,
        ..report(host)
    })
}

pub fn uninstall_pi(host: Host, target: &Target) -> Result<InstallReport, lam_core::LamError> {
    let path = extension_path(host, target);
    if !path.exists() {
        return Ok(report(host));
    }
    std::fs::remove_file(&path).map_err(|e| lam_core::LamError::io(e.to_string()))?;
    Ok(InstallReport {
        changed: true,
        ..report(host)
    })
}

pub fn status_pi(host: Host, target: &Target) -> Result<HostStatus, lam_core::LamError> {
    Ok(HostStatus {
        host: host.as_str(),
        hooks_installed: extension_path(host, target).exists(),
        mcp_installed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_once_and_uninstalls_for_each_host() {
        let home = tempfile::tempdir().expect("tempdir");
        let target = Target {
            home: home.path().to_path_buf(),
            binary: PathBuf::from("/opt/lam/agent-memory"),
            data_home: home.path().join("data dir"),
        };
        for host in [Host::Pi, Host::Omp] {
            assert!(install_pi(host, &target).expect("install").changed);
            assert!(!install_pi(host, &target).expect("again").changed);
            let text = std::fs::read_to_string(extension_path(host, &target)).expect("file");
            assert!(text.contains(&format!("LAM_HOST = \"{}\"", host.as_str())));
            assert!(!text.contains("__LAM_"));
            assert!(status_pi(host, &target).expect("status").hooks_installed);
            assert!(uninstall_pi(host, &target).expect("uninstall").changed);
            assert!(!status_pi(host, &target).expect("status").hooks_installed);
        }
    }
}
