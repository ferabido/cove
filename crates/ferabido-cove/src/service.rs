//! `ferabido-cove service install` (E14.6): a hardened systemd unit for the instance, and a timer for daily
//! backups. The command writes files and says what to run next; it starts no program (no `systemctl`).
//!
//! The unit runs the server as an unprivileged user with a read-only system, a private `/tmp`, no
//! capabilities (SSH or HTTP on a port below 1024 needs `--bind-low-ports`, which adds
//! `CAP_NET_BIND_SERVICE`), only the address families it needs, a system call filter and no write access
//! outside the data directory. `docs/operations/service.md` lists the score of `systemd-analyze
//! security` it reaches.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use clap::Args;

/// `ferabido-cove service install`: the arguments.
#[derive(Debug, Args)]
pub struct InstallArgs {
    /// The user the service runs as; it must exist (`useradd --system --home /var/lib/ferabido-cove ferabido-cove`).
    #[arg(long, default_value = "ferabido-cove")]
    pub user: String,
    /// The group the service runs as; the user's name when absent.
    #[arg(long)]
    pub group: Option<String>,
    /// The program file; the one that runs this command when absent.
    #[arg(long, value_name = "PATH")]
    pub binary: Option<PathBuf>,
    /// The configuration file the service reads; none when absent (environment and defaults).
    #[arg(long = "config-file", value_name = "PATH")]
    pub config_file: Option<PathBuf>,
    /// Allow binding ports below 1024 (HTTP on 80 or 443, SSH on 22).
    #[arg(long)]
    pub bind_low_ports: bool,
    /// Where to write the files; `--print` shows them instead.
    #[arg(long, value_name = "DIR", default_value = "/etc/systemd/system")]
    pub unit_dir: PathBuf,
    /// Print the files to standard output instead of writing them.
    #[arg(long)]
    pub print: bool,
    /// Also write the daily backup service and timer.
    #[arg(long)]
    pub with_backup_timer: bool,
    /// Where the timer writes its backups (the `.tar.gz` file names carry the time).
    #[arg(long, value_name = "DIR", default_value = "/var/backups/ferabido-cove")]
    pub backup_dir: PathBuf,
}

/// What the unit is made of.
#[derive(Debug, Clone)]
pub struct UnitSpec {
    /// The user.
    pub user: String,
    /// The group.
    pub group: String,
    /// The program file.
    pub binary: PathBuf,
    /// The configuration file.
    pub config_file: Option<PathBuf>,
    /// The data directory.
    pub data_dir: PathBuf,
    /// Allow low ports.
    pub bind_low_ports: bool,
    /// The backup directory of the timer.
    pub backup_dir: PathBuf,
}

/// The text of `ferabido-cove.service`.
pub fn unit_text(spec: &UnitSpec) -> String {
    let mut exec = format!("{}", spec.binary.display());
    if let Some(config) = &spec.config_file {
        let _ = write!(exec, " --config {}", config.display());
    }
    let _ = write!(exec, " --data-dir {} serve", spec.data_dir.display());
    let caps = if spec.bind_low_ports {
        "CAP_NET_BIND_SERVICE"
    } else {
        ""
    };
    let ambient = if spec.bind_low_ports {
        "AmbientCapabilities=CAP_NET_BIND_SERVICE\n"
    } else {
        ""
    };
    format!(
        "# Written by `ferabido-cove service install`.\n\
[Unit]\n\
Description=ferabido-cove, a git forge with MCP\n\
Documentation=https://github.com/ferabido/cove\n\
After=network-online.target\n\
Wants=network-online.target\n\
\n\
[Service]\n\
Type=simple\n\
User={user}\n\
Group={group}\n\
ExecStart={exec}\n\
Restart=on-failure\n\
RestartSec=2\n\
# A graceful stop waits for requests in flight (http.shutdown_grace_secs, 30 s by default).\n\
TimeoutStopSec=90\n\
KillSignal=SIGTERM\n\
LimitNOFILE=65536\n\
UMask=0077\n\
# The data directory is created and owned by the service user.\n\
ReadWritePaths={data}\n\
\n\
# Hardening\n\
NoNewPrivileges=yes\n\
CapabilityBoundingSet={caps}\n\
{ambient}\
ProtectSystem=strict\n\
ProtectHome=yes\n\
PrivateTmp=yes\n\
PrivateDevices=yes\n\
PrivateUsers={private_users}\n\
ProtectKernelTunables=yes\n\
ProtectKernelModules=yes\n\
ProtectKernelLogs=yes\n\
ProtectControlGroups=yes\n\
ProtectClock=yes\n\
ProtectHostname=yes\n\
ProtectProc=invisible\n\
ProcSubset=pid\n\
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX\n\
RestrictNamespaces=yes\n\
RestrictRealtime=yes\n\
RestrictSUIDSGID=yes\n\
LockPersonality=yes\n\
MemoryDenyWriteExecute=yes\n\
RemoveIPC=yes\n\
SystemCallArchitectures=native\n\
SystemCallFilter=@system-service\n\
SystemCallFilter=~@privileged @resources\n\
\n\
[Install]\n\
WantedBy=multi-user.target\n",
        user = spec.user,
        group = spec.group,
        data = spec.data_dir.display(),
        private_users = if spec.bind_low_ports { "no" } else { "yes" },
    )
}

/// The text of `ferabido-cove-backup.service`: one backup into the backup directory through the control
/// socket of the running instance.
pub fn backup_service_text(spec: &UnitSpec) -> String {
    let mut base = format!("{}", spec.binary.display());
    if let Some(config) = &spec.config_file {
        let _ = write!(base, " --config {}", config.display());
    }
    let _ = write!(base, " --data-dir {}", spec.data_dir.display());
    format!(
        "# Written by `ferabido-cove service install`.\n\
[Unit]\n\
Description=Backup of ferabido-cove\n\
After=ferabido-cove.service\n\
\n\
[Service]\n\
Type=oneshot\n\
User={user}\n\
Group={group}\n\
UMask=0077\n\
ReadWritePaths={data} {backups}\n\
# The archive name carries the date; old ones are removed after 14 days.\n\
ExecStart=/bin/sh -c '{base} backup {backups}/ferabido-cove-$(date +%%Y%%m%%dT%%H%%M%%S).tar.gz'\n\
ExecStartPost=/usr/bin/find {backups} -name 'ferabido-cove-*.tar.gz' -mtime +14 -delete\n\
NoNewPrivileges=yes\n\
ProtectSystem=strict\n\
ProtectHome=yes\n\
PrivateTmp=yes\n\
PrivateDevices=yes\n\
RestrictAddressFamilies=AF_UNIX\n\
SystemCallFilter=@system-service\n\
SystemCallArchitectures=native\n",
        user = spec.user,
        group = spec.group,
        data = spec.data_dir.display(),
        backups = spec.backup_dir.display(),
    )
}

/// The text of `ferabido-cove-backup.timer`.
pub fn backup_timer_text() -> String {
    "# Written by `ferabido-cove service install`.\n\
[Unit]\n\
Description=Daily backup of ferabido-cove\n\
\n\
[Timer]\n\
OnCalendar=*-*-* 03:30:00\n\
RandomizedDelaySec=15min\n\
Persistent=true\n\
\n\
[Install]\n\
WantedBy=timers.target\n"
        .to_owned()
}

/// Runs `ferabido-cove service install`: writes the files (or prints them) and returns what to tell the user.
///
/// # Errors
/// A message when a file cannot be written.
pub fn install(args: &InstallArgs, data_dir: &Path) -> Result<String, String> {
    let binary = match &args.binary {
        Some(path) => path.clone(),
        None => std::env::current_exe().map_err(|e| format!("cannot find the program file: {e}"))?,
    };
    let data_dir = std::path::absolute(data_dir).map_err(|e| format!("{}: {e}", data_dir.display()))?;
    let spec = UnitSpec {
        user: args.user.clone(),
        group: args.group.clone().unwrap_or_else(|| args.user.clone()),
        binary,
        config_file: args.config_file.clone(),
        data_dir,
        bind_low_ports: args.bind_low_ports,
        backup_dir: args.backup_dir.clone(),
    };
    let mut files = vec![("ferabido-cove.service", unit_text(&spec))];
    if args.with_backup_timer {
        files.push(("ferabido-cove-backup.service", backup_service_text(&spec)));
        files.push(("ferabido-cove-backup.timer", backup_timer_text()));
    }
    let mut report = String::new();
    if args.print {
        for (name, text) in &files {
            let _ = write!(report, "# ---- {name}\n{text}");
        }
        return Ok(report);
    }
    for (name, text) in &files {
        let path = args.unit_dir.join(name);
        std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let _ = writeln!(report, "wrote {}", path.display());
    }
    let _ = writeln!(
        report,
        "next:\n  install -d -o {user} -g {group} -m 0700 {data}\n  systemctl daemon-reload\n  systemctl enable --now ferabido-cove.service",
        user = spec.user,
        group = spec.group,
        data = spec.data_dir.display()
    );
    if args.with_backup_timer {
        let _ = writeln!(
            report,
            "  install -d -o {user} -g {group} -m 0700 {backups}\n  systemctl enable --now ferabido-cove-backup.timer",
            user = spec.user,
            group = spec.group,
            backups = spec.backup_dir.display()
        );
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(low: bool) -> UnitSpec {
        UnitSpec {
            user: "git".into(),
            group: "git".into(),
            binary: "/usr/local/bin/ferabido-cove".into(),
            config_file: Some("/etc/ferabido-cove/config.toml".into()),
            data_dir: "/var/lib/ferabido-cove".into(),
            bind_low_ports: low,
            backup_dir: "/var/backups/ferabido-cove".into(),
        }
    }

    #[test]
    fn the_unit_is_hardened_and_names_the_instance() {
        let text = unit_text(&spec(false));
        for line in [
            "ExecStart=/usr/local/bin/ferabido-cove --config /etc/ferabido-cove/config.toml --data-dir /var/lib/ferabido-cove serve",
            "User=git",
            "NoNewPrivileges=yes",
            "ProtectSystem=strict",
            "ReadWritePaths=/var/lib/ferabido-cove",
            "CapabilityBoundingSet=\n",
            "MemoryDenyWriteExecute=yes",
            "RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX",
            "SystemCallFilter=@system-service",
            "PrivateUsers=yes",
        ] {
            assert!(text.contains(line), "missing {line:?} in\n{text}");
        }
        assert!(!text.contains("AmbientCapabilities"));
    }

    #[test]
    fn low_ports_add_one_capability_only() {
        let text = unit_text(&spec(true));
        assert!(text.contains("CapabilityBoundingSet=CAP_NET_BIND_SERVICE"));
        assert!(text.contains("AmbientCapabilities=CAP_NET_BIND_SERVICE"));
        assert!(text.contains("PrivateUsers=no"));
    }

    #[test]
    fn the_backup_unit_runs_the_backup_command() {
        let text = backup_service_text(&spec(false));
        assert!(text.contains("backup /var/backups/ferabido-cove/ferabido-cove-$(date"));
        assert!(backup_timer_text().contains("Persistent=true"));
    }
}
