use std::{collections::BTreeMap, time::Duration};

use russh::{Channel, ChannelMsg, client};
use tokio::time::{Instant, MissedTickBehavior, interval, timeout, timeout_at};

use crate::{Event, Events, Handler};

const INTERVAL: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_secs(2);
const OUTPUT_LIMIT: usize = 128 * 1024;
const COMMAND: &str = r#"sh -c '
export LC_ALL=C TZ=UTC0
[ "$(uname -s)" = Linux ] || exit 1
printf "%s\n" "@linux"
printf "%s\n" "@stat"; head -n 1 /proc/stat
printf "%s\n" "@mem"; cat /proc/meminfo
printf "%s\n" "@net"; cat /proc/net/dev
printf "%s\n" "@uptime"; cat /proc/uptime
printf "%s\n" "@load"; cat /proc/loadavg
printf "%s\n" "@mounts"
timeout -s KILL 1 true || exit 1
timeout -s KILL 1 df -aPTk
case "$?" in
    124|125|126|127|137) exit 1 ;;
esac
if records=$(who); then
    printf "%s\n" "@users"
    now=$(date +%s)
    printf "%s\n" "$records" |
    while read -r user tty first second third origin; do
        [ -n "$user" ] || continue
        case "$first" in
            ????-??-??)
                stamp="$first $second"
                if [ -n "$origin" ]; then origin="$third $origin"; else origin="$third"; fi
                ;;
            *)
                stamp="$first $second $third"
                ;;
        esac
        since=$(date -d "$stamp" +%s 2>/dev/null) || since=$now
        case "$first" in
            ????-??-??) ;;
            *)
                if [ "$since" -gt "$now" ]; then
                    since=$(date -d "$stamp last year" +%s 2>/dev/null) || since=$now
                fi
                ;;
        esac
        printf "%s\t%s\t%s\t%s\n" "$user" "$tty" "$origin" "$(( since <= now ? now - since : 0 ))"
    done
fi
printf "%s\n" "@end"
'"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub used: u64,
    pub total: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Mount {
    pub path: String,
    pub filesystem: String,
    pub device: String,
    pub used: u64,
    pub total: u64,
    pub percent: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub sessions: usize,
    pub origins: Vec<String>,
    pub oldest_seconds: u64,
}

#[derive(Debug)]
pub struct Sample {
    pub cpu_percent: Option<f32>,
    pub memory: Option<Memory>,
    pub network: Option<(f64, f64)>,
    pub uptime: Option<u64>,
    pub load: Option<[f64; 3]>,
    pub mounts: Vec<Mount>,
    pub users: Option<Vec<User>>,
}

#[derive(Default)]
struct Counters {
    cpu: Option<(u64, u64)>,
    network: Option<(u64, u64)>,
}

pub(super) async fn poll(session: &client::Handle<Handler>, events: &Events) {
    let mut timer = interval(INTERVAL);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut previous: Option<(Counters, Instant)> = None;
    loop {
        timer.tick().await;
        let at = Instant::now();
        let deadline = at + TIMEOUT;
        let open = session.channel_open_session();
        tokio::pin!(open);
        let bytes = match timeout_at(deadline, &mut open).await {
            Ok(Ok(channel)) => collect(channel, deadline, events).await,
            Ok(Err(_)) => None,
            Err(_) => {
                if events.send(Event::Monitor(None)).await.is_err() {
                    return;
                }
                previous = None;
                if let Ok(channel) = open.await {
                    let _ = timeout(Duration::from_millis(250), channel.close()).await;
                }
                continue;
            }
        };
        let result = bytes.and_then(|bytes| {
            let (mut sample, counters) = parse(&String::from_utf8_lossy(&bytes))?;
            if let Some((before, when)) = previous.take() {
                sample.rates(&counters, &before, (at - when).as_secs_f64());
            }
            previous = Some((counters, at));
            Some(sample)
        });
        if result.is_none() {
            previous = None;
        }
        if events.send(Event::Monitor(result)).await.is_err() {
            return;
        }
    }
}

async fn collect(
    mut channel: Channel<client::Msg>,
    deadline: Instant,
    events: &Events,
) -> Option<Vec<u8>> {
    let result = timeout_at(deadline, async {
        channel.exec(true, COMMAND).await.ok()?;
        let mut output = Vec::new();
        let mut size = 0;
        let mut status = None;
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { ref data } | ChannelMsg::ExtendedData { ref data, .. } => {
                    size += data.len();
                    if size > OUTPUT_LIMIT {
                        return None;
                    }
                    if matches!(message, ChannelMsg::Data { .. }) {
                        output.extend_from_slice(data);
                    }
                }
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                ChannelMsg::Failure | ChannelMsg::ExitSignal { .. } => return None,
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        (status == Some(0)).then_some(output)
    })
    .await;
    match result {
        Ok(Some(output)) => Some(output),
        Ok(None) => {
            let _ = timeout(Duration::from_millis(250), channel.close()).await;
            None
        }
        Err(_) => {
            if events.send(Event::Monitor(None)).await.is_ok() {
                // Keep draining the old channel without buffering; a hard NFS mount can
                // delay even SIGKILL. Do not launch another probe while that exec is open.
                while let Some(message) = channel.wait().await {
                    if matches!(message, ChannelMsg::Close | ChannelMsg::Failure) {
                        break;
                    }
                }
            }
            None
        }
    }
}

impl Sample {
    fn rates(&mut self, current: &Counters, previous: &Counters, seconds: f64) {
        self.cpu_percent = delta(current.cpu, previous.cpu).and_then(|(busy, total)| {
            (total > 0 && busy <= total).then_some(100.0 * (busy as f32 / total as f32))
        });
        self.network = delta(current.network, previous.network).and_then(|(down, up)| {
            (seconds > 0.0).then_some((down as f64 / seconds, up as f64 / seconds))
        });
    }
}

fn delta(current: Option<(u64, u64)>, previous: Option<(u64, u64)>) -> Option<(u64, u64)> {
    let ((a, b), (x, y)) = (current?, previous?);
    Some((a.checked_sub(x)?, b.checked_sub(y)?))
}

fn parse(output: &str) -> Option<(Sample, Counters)> {
    let mut section = "";
    let mut linux = false;
    let mut finished = false;
    let mut counters = Counters::default();
    let (mut total, mut available) = (None, None);
    let (mut uptime, mut load) = (None, None);
    let mut mounts = Vec::new();
    let mut users = None::<BTreeMap<String, User>>;
    for line in output.lines() {
        match line {
            "@linux" => linux = true,
            "@end" => {
                finished = true;
                break;
            }
            "@stat" | "@mem" | "@net" | "@uptime" | "@load" | "@mounts" => section = line,
            "@users" => {
                section = line;
                users = Some(BTreeMap::new());
            }
            _ => match section {
                "@stat" => counters.cpu = counters.cpu.or_else(|| cpu(line)),
                "@mem" => {
                    if let Some((name, value)) = line.split_once(':') {
                        let bytes = value
                            .split_whitespace()
                            .next()
                            .and_then(|n| n.parse::<u64>().ok())
                            .and_then(|v| v.checked_mul(1024));
                        match name {
                            "MemTotal" => total = bytes,
                            "MemAvailable" => available = bytes,
                            _ => {}
                        }
                    }
                }
                "@net" => {
                    if let Some((rx, tx)) = interface(line) {
                        let (down, up) = counters.network.unwrap_or_default();
                        counters.network = Some((down.saturating_add(rx), up.saturating_add(tx)));
                    }
                }
                "@uptime" => {
                    uptime = uptime.or_else(|| {
                        line.split_whitespace()
                            .next()?
                            .split('.')
                            .next()?
                            .parse()
                            .ok()
                    })
                }
                "@load" => {
                    load = load.or_else(|| {
                        let mut numbers = line
                            .split_whitespace()
                            .map(|v| v.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0));
                        Some([numbers.next()??, numbers.next()??, numbers.next()??])
                    })
                }
                "@mounts" => {
                    if let Some(mount) = mount(line) {
                        mounts.push(mount);
                    }
                }
                "@users" => {
                    if let Some(users) = &mut users {
                        add_user(users, line);
                    }
                }
                _ => {}
            },
        }
    }
    let memory = total
        .zip(available)
        .filter(|(total, available)| *total > 0 && available <= total)
        .map(|(total, available)| Memory {
            total,
            used: total - available,
        });
    if !linux || !finished || (counters.cpu.is_none() && memory.is_none() && uptime.is_none()) {
        return None;
    }
    Some((
        Sample {
            cpu_percent: None,
            memory,
            network: None,
            uptime,
            load,
            mounts,
            users: users.map(|users| users.into_values().collect()),
        },
        counters,
    ))
}

fn cpu(line: &str) -> Option<(u64, u64)> {
    let mut words = line.split_whitespace();
    if words.next()? != "cpu" {
        return None;
    }
    let values = words
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let idle = values
        .get(3)?
        .checked_add(values.get(4).copied().unwrap_or(0))?;
    let total = values.into_iter().try_fold(0u64, u64::checked_add)?;
    Some((total.checked_sub(idle)?, total))
}

fn interface(line: &str) -> Option<(u64, u64)> {
    let (name, stats) = line.rsplit_once(':')?;
    if name.trim() == "lo" {
        return None;
    }
    let mut words = stats.split_whitespace();
    Some((words.next()?.parse().ok()?, words.nth(7)?.parse().ok()?))
}

fn mount(line: &str) -> Option<Mount> {
    line.rmatch_indices(char::is_whitespace)
        .find_map(|(index, separator)| {
            let path = &line[index + separator.len()..];
            path.starts_with('/')
                .then(|| mount_fields(&line[..index], path))
                .flatten()
        })
}

fn mount_fields(mut line: &str, path: &str) -> Option<Mount> {
    let mut field = || {
        let (rest, value) = line.trim_end().rsplit_once(char::is_whitespace)?;
        line = rest;
        Some(value)
    };
    let usage = field()?;
    let available = field()?;
    if !available.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let used = field()?.parse::<u64>().ok()?.checked_mul(1024)?;
    let total = field()?.parse::<u64>().ok()?.checked_mul(1024)?;
    let filesystem = field()?.into();
    let percent = if usage == "-" && total == 0 {
        0
    } else {
        usage.strip_suffix('%')?.parse().ok()?
    };
    Some(Mount {
        path: path.into(),
        filesystem,
        device: line.trim().into(),
        used,
        total,
        percent,
    })
}

fn add_user(users: &mut BTreeMap<String, User>, line: &str) {
    let [name, tty, origin, seconds] = line.splitn(4, '\t').collect::<Vec<_>>()[..] else {
        return;
    };
    let Ok(seconds) = seconds.parse() else { return };
    if name.is_empty() {
        return;
    }
    let origin = origin
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .unwrap_or(origin);
    let origin = if origin.is_empty() { tty } else { origin };
    let user = users.entry(name.into()).or_insert_with(|| User {
        name: name.into(),
        sessions: 0,
        origins: Vec::new(),
        oldest_seconds: 0,
    });
    user.sessions += 1;
    user.oldest_seconds = user.oldest_seconds.max(seconds);
    if !user.origins.iter().any(|value| value == origin) {
        user.origins.push(origin.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_keeps_partial_df_output_but_rejects_timeout_failures() {
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};

        let dir = tempfile::tempdir().unwrap();
        let timed = dir.path().join("timeout");
        fs::write(
            &timed,
            concat!(
                "#!/bin/sh\n",
                "[ -z \"$REJECT_TIMEOUT\" ] || exit 1\n",
                "case \"$*\" in\n",
                "  '-s KILL 1 true') exit 0 ;;\n",
                "  '-s KILL 1 df -aPTk') ;;\n",
                "  *) exit 125 ;;\n",
                "esac\n",
                "[ -n \"$NO_MOUNTS\" ] || printf '%s\\n' '/dev/test ext4 800 600 200 75% /'\n",
                "exit \"$DF_STATUS\"\n",
            ),
        )
        .unwrap();
        fs::set_permissions(timed, fs::Permissions::from_mode(0o700)).unwrap();
        let run = |reject, status: u8, no_mounts| {
            Command::new("sh")
                .args(["-c", COMMAND])
                .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
                .env("REJECT_TIMEOUT", reject)
                .env("DF_STATUS", status.to_string())
                .env("NO_MOUNTS", no_mounts)
                .output()
                .unwrap()
        };
        let accepted = run("", 1, "");
        assert!(accepted.status.success());
        let output = String::from_utf8(accepted.stdout).unwrap();
        assert_eq!(parse(&output).unwrap().0.mounts[0].device, "/dev/test");
        let empty = run("", 1, "1");
        assert!(empty.status.success());
        assert!(
            parse(&String::from_utf8(empty.stdout).unwrap())
                .unwrap()
                .0
                .mounts
                .is_empty()
        );
        let rejected = run("1", 0, "");
        assert!(!rejected.status.success());
        assert!(parse(&String::from_utf8(rejected.stdout).unwrap()).is_none());
        for status in [124, 125, 126, 127, 137] {
            let rejected = run("", status, "");
            assert!(!rejected.status.success());
            assert!(parse(&String::from_utf8(rejected.stdout).unwrap()).is_none());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_accepts_iso_and_month_name_who_output() {
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};

        let dir = tempfile::tempdir().unwrap();
        let who = dir.path().join("who");
        fs::write(
            &who,
            concat!(
                "#!/bin/sh\ncat <<'EOF'\n",
                "iso pts/2 2001-12-19 13:42 (10.0.0.1)\n",
                "month pts/3 Dec  19 13:42 (10.0.0.2)\n",
                "local tty1 Dec 19 13:42\nEOF\n",
            ),
        )
        .unwrap();
        fs::set_permissions(who, fs::Permissions::from_mode(0o700)).unwrap();
        let output = Command::new("sh")
            .args(["-c", COMMAND])
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .output()
            .unwrap();
        assert!(output.status.success());
        let (sample, _) = parse(&String::from_utf8(output.stdout).unwrap()).unwrap();
        let users = sample.users.unwrap();
        assert_eq!(users[0].origins, ["10.0.0.1"]);
        assert_eq!(users[1].origins, ["tty1"]);
        assert_eq!(users[2].origins, ["10.0.0.2"]);
        assert!(users[0].oldest_seconds > 0);
        assert_eq!(users[1].oldest_seconds, users[2].oldest_seconds);
    }

    #[test]
    fn parses_linux_mounts_including_nfs_and_groups_user_sessions() {
        let output = concat!(
            "banner\n@linux\n@stat\ncpu 100 10 40 600 50 10 20 0 4 5\n",
            "@mem\nMemTotal: 8192 kB\nMemAvailable: 3072 kB\n",
            "@net\nlo: 11 0 0 0 0 0 0 0 12\neth0: 100 0 0 0 0 0 0 0 160\nens4: 200 0 0 0 0 0 0 0 20\n",
            "@uptime\n4810.84 1044.1\n@load\n0.42 0.51 0.48 1/5 1234\n",
            "@mounts\nFilesystem Type 1024-blocks Used Available Capacity Mounted on\n",
            "/dev/vda1 ext4 100 40 60 40% /\n",
            "unparseable\n/dev/vda2 xfs 100 72 28 72% /var\n",
            "nas:/exports/docs nfs4 500 450 50 90% /srv/team docs\n",
            "proc proc 0 0 0 - /proc\n",
            "@users\nops\tpts/0\t(10.0.0.2)\t3600\nops\tpts/1\t(10.0.0.3)\t30\n",
            "root\ttty1\t\t50\nbad\tline\n@end\n",
        );
        let (sample, counters) = parse(output).unwrap();
        assert_eq!(counters.cpu, Some((180, 830)));
        assert_eq!(counters.network, Some((300, 180)));
        assert_eq!(
            sample.memory,
            Some(Memory {
                total: 8192 * 1024,
                used: 5120 * 1024
            })
        );
        assert_eq!(sample.uptime, Some(4810));
        assert_eq!(sample.load, Some([0.42, 0.51, 0.48]));
        assert_eq!(sample.mounts.len(), 4);
        assert_eq!(sample.mounts[0].path, "/");
        assert_eq!(sample.mounts[1].percent, 72);
        assert_eq!(
            sample.mounts[2],
            Mount {
                path: "/srv/team docs".into(),
                filesystem: "nfs4".into(),
                device: "nas:/exports/docs".into(),
                used: 450 * 1024,
                total: 500 * 1024,
                percent: 90,
            }
        );
        let users = sample.users.unwrap();
        assert_eq!(users.len(), 2);
        assert_eq!(
            users[0],
            User {
                name: "ops".into(),
                sessions: 2,
                origins: vec!["10.0.0.2".into(), "10.0.0.3".into()],
                oldest_seconds: 3600,
            }
        );
        assert_eq!(users[1].origins, ["tty1"]);
    }

    #[test]
    fn parses_df_sources_and_mount_points_containing_spaces() {
        assert_eq!(
            mount("nas:/share name nfs4 800 600 200 75% /srv/team docs"),
            Some(Mount {
                path: "/srv/team docs".into(),
                filesystem: "nfs4".into(),
                device: "nas:/share name".into(),
                used: 600 * 1024,
                total: 800 * 1024,
                percent: 75,
            })
        );
    }

    #[test]
    fn tolerates_missing_metrics_but_requires_complete_linux_output() {
        assert!(parse("FreeBSD\n@end").is_none());
        assert!(parse("@linux\n@uptime\n500.0").is_none());
        let (sample, _) = parse("@linux\n@load\nNaN 0 0\n@uptime\n505.1\n@users\n@end").unwrap();
        assert_eq!(sample.load, None);
        assert_eq!(sample.users, Some(vec![]));
        assert_eq!(sample.memory, None);
        assert!(
            parse("@linux\n@uptime\n505.1\n@end")
                .unwrap()
                .0
                .users
                .is_none()
        );
    }

    #[test]
    fn calculates_rates_from_deltas_only_for_monotonic_counters() {
        let (mut sample, _) = parse("@linux\n@uptime\n100\n@end").unwrap();
        let a = Counters {
            cpu: Some((20, 100)),
            network: Some((100, 40)),
        };
        let b = Counters {
            cpu: Some((45, 200)),
            network: Some((400, 100)),
        };
        sample.rates(&b, &a, 3.0);
        assert_eq!(sample.cpu_percent, Some(25.0));
        assert_eq!(sample.network, Some((100.0, 20.0)));
        sample.rates(&a, &b, 3.0);
        assert_eq!(sample.cpu_percent, None);
        assert_eq!(sample.network, None);
    }
}
