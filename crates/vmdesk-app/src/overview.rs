//! The Overview tab, below the current-work card: the VM's last snapshot as a dashboard.

use std::collections::{BTreeMap, HashSet};

use chrono::Utc;
use gpui::{AnyElement, Context, Div, FontWeight, div, prelude::*, px, rgb};
use vmdesk_core::human::{ago, duration};
use vmdesk_db::TimelineEntry;
use vmdesk_proto::{Disk, RepoInfo, Snapshot};

use crate::kit::{card, col, count_badge, dot, label, mono, table};
use crate::launch::Launch;
use crate::theme::{MONO, palette, radius, space, text, tint};
use crate::timeline_view::{describe, marker, sentence, time_cell};
use crate::ui::{AppView, Tab};

/// A list that starts cut short, with a button to show all of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum List {
    Disks,
    Running,
    Repos,
    Ports,
    Processes,
}

impl List {
    fn id(self) -> &'static str {
        match self {
            Self::Disks => "show-disks",
            Self::Running => "show-running",
            Self::Repos => "show-repos",
            Self::Ports => "show-ports",
            Self::Processes => "show-processes",
        }
    }

    /// How many rows show before the rest is asked for.
    fn limit(self) -> usize {
        match self {
            Self::Disks => 3,
            Self::Running | Self::Ports => 6,
            Self::Repos => 5,
            Self::Processes => 8,
        }
    }
}

/// The Overview below the current-work card: the system's figures, then what runs and the
/// repositories beside what happened and the ports, then the processes. `expanded` lists
/// show in full.
pub fn render(
    s: &Snapshot,
    recent: &[TimelineEntry],
    expanded: &HashSet<List>,
    cx: &mut Context<AppView>,
) -> Div {
    // Two separate columns, so a long list on one side leaves no hole on the other.
    let column = || {
        div()
            .flex_1()
            .min_w(px(320.))
            .flex()
            .flex_col()
            .gap(space::L)
    };
    div()
        .flex()
        .flex_col()
        .gap(space::L)
        .child(system(s, expanded, cx))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .gap(space::L)
                .child(
                    column()
                        .child(running(s, expanded, cx))
                        .child(repos(s, expanded, cx)),
                )
                .child(
                    column()
                        .child(activity(recent, cx))
                        .child(ports(s, expanded, cx)),
                ),
        )
        .child(processes(s, expanded, cx))
        .when(!s.unavailable.is_empty(), |d| {
            d.child(label(format!(
                "Not collected: {}",
                s.unavailable.join("; ")
            )))
        })
}

/// Cuts `rows` to the list's limit unless it is expanded. With it, the button that shows
/// the rest, when there is any.
fn capped<T>(
    list: List,
    mut rows: Vec<T>,
    expanded: &HashSet<List>,
    cx: &mut Context<AppView>,
) -> (Vec<T>, Option<AnyElement>) {
    let total = rows.len();
    if total <= list.limit() {
        return (rows, None);
    }
    let all = expanded.contains(&list);
    if !all {
        rows.truncate(list.limit());
    }
    let button = div()
        .id(list.id())
        .debug_selector(move || list.id().to_owned())
        .pt(space::XS)
        .cursor_pointer()
        .text_size(text::META)
        .text_color(rgb(palette().accent))
        .hover(|s| s.text_color(rgb(palette().accent_hover)))
        .child(if all {
            "Show fewer".to_owned()
        } else {
            format!("Show all {total}")
        })
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_list(list, cx)));
    (rows, Some(button.into_any_element()))
}

/// How full a disk is, 0 to 1.
fn share(used: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.;
    }
    #[allow(clippy::cast_precision_loss)] // a bar's width needs no precision
    let share = used as f32 / total as f32;
    share.clamp(0., 1.)
}

/// The host in one line, over its figures: uptime, load, memory and the disks, fullest first.
fn system(s: &Snapshot, expanded: &HashSet<List>, cx: &mut Context<AppView>) -> Div {
    let sys = &s.system;
    let mut disks: Vec<&Disk> = sys.disks.iter().collect();
    disks.sort_by(|a, b| share(b.used_kb, b.total_kb).total_cmp(&share(a.used_kb, a.total_kb)));
    let (disks, more) = capped(List::Disks, disks, expanded, cx);
    let figures = [
        figure(
            "Uptime",
            duration(i64::try_from(sys.uptime_secs).unwrap_or(0)),
            None,
        ),
        figure(
            &format!("Load · {} CPUs", sys.cpus),
            format!("{:.2}", sys.load[0]),
            None,
        ),
        figure(
            "Memory",
            format!("{} / {}", gb(sys.mem_used_kb), gb(sys.mem_total_kb)),
            Some(share(sys.mem_used_kb, sys.mem_total_kb)),
        ),
    ]
    .into_iter()
    .chain(disks.into_iter().map(|d| {
        figure(
            &format!("Disk {}", d.mount),
            format!("{} / {}", gb(d.used_kb), gb(d.total_kb)),
            Some(share(d.used_kb, d.total_kb)),
        )
    }));
    let host = format!("{} · {} · kernel {}", sys.hostname, sys.os, sys.kernel);
    panel("System")
        .child(
            heading("System", None)
                .child(div().flex_1().min_w_0().truncate().child(label(host)))
                .children(
                    s.taken_at
                        .map(|t| label(format!("{} ago", ago((Utc::now() - t).num_seconds())))),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_x(space::XL)
                .gap_y(space::M)
                .children(figures),
        )
        .children(more)
}

/// One figure, with a usage bar when it is a share of a whole.
fn figure(caption: &str, value: String, share: Option<f32>) -> Div {
    div()
        .flex_1()
        .min_w(px(130.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(label(caption.to_owned()).truncate())
        .child(
            div()
                .text_size(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .child(value),
        )
        .when_some(share, |d, share| {
            let fill = match share {
                s if s >= 0.9 => palette().red,
                s if s >= 0.75 => palette().amber,
                _ => palette().accent,
            };
            d.child(
                div()
                    .mt(px(4.))
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(rgb(palette().hover))
                    .child(
                        div()
                            .h_full()
                            .w(gpui::relative(share))
                            .rounded_full()
                            .bg(rgb(fill)),
                    ),
            )
        })
}

/// Tmux sessions and containers, one line each: the live ones first.
fn running(s: &Snapshot, expanded: &HashSet<List>, cx: &mut Context<AppView>) -> Div {
    let tmux = s.tmux.iter().map(|t| {
        let right = if t.attached {
            "tmux · attached".to_owned()
        } else {
            format!("tmux · {}", since(t.created))
        };
        let open = vec![("Attach", Launch::Tmux(t.name.clone()))];
        (t.attached, t.name.clone(), right, false, open)
    });
    let containers = s.containers.iter().map(|c| {
        let live = c.state == "running";
        let right = if live {
            c.image.clone()
        } else {
            format!("{} · {}", c.image, c.state)
        };
        let mut open = vec![("Logs", Launch::Logs(c.name.clone()))];
        if live {
            open.insert(0, ("Shell", Launch::Container(c.name.clone())));
        }
        (live, c.name.clone(), right, true, open)
    });
    let mut rows: Vec<_> = tmux.chain(containers).collect();
    rows.sort_by_key(|(live, ..)| !live);
    let total = rows.len();
    let (rows, more) = capped(List::Running, rows, expanded, cx);
    let lines = rows.into_iter().map(|(live, name, right, code, open)| {
        line()
            .child(dot(
                if live {
                    palette().green
                } else {
                    palette().text_muted
                },
                7.,
            ))
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(
                label(right)
                    .max_w(gpui::relative(0.45))
                    .truncate()
                    .when(code, |d| d.font_family(MONO)),
            )
            .children(
                open.into_iter()
                    .map(|(what, launch)| action(what, launch, cx)),
            )
    });
    list(
        "Running",
        total,
        "No tmux sessions or containers.",
        lines.collect(),
        more,
    )
}

/// The repositories, those with uncommitted changes first, then by newest commit.
fn repos(s: &Snapshot, expanded: &HashSet<List>, cx: &mut Context<AppView>) -> Div {
    let mut rows: Vec<&RepoInfo> = s.repos.iter().collect();
    rows.sort_by_key(|r| {
        let newest = r.last_commit.as_ref().map_or(0, |c| c.time);
        (r.dirty == 0, std::cmp::Reverse(newest))
    });
    let (rows, more) = capped(List::Repos, rows, expanded, cx);
    let lines = rows.into_iter().map(|r| {
        let branch = r.branch.as_deref().unwrap_or("(detached)");
        let mut state = Vec::new();
        if r.dirty > 0 {
            state.push(format!("{} modified", r.dirty));
        }
        if let Some(n) = r.ahead.filter(|n| *n > 0) {
            state.push(format!("{n} ahead"));
        }
        if let Some(n) = r.behind.filter(|n| *n > 0) {
            state.push(format!("{n} behind"));
        }
        let pending = !state.is_empty();
        let commit = r
            .last_commit
            .as_ref()
            .map_or_default(|c| format!("{} · {}", since(c.time), c.subject));
        div()
            .py(px(5.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(MONO)
                            .text_size(text::META)
                            .child(r.path.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(text::META)
                            .text_color(rgb(if pending {
                                palette().orange
                            } else {
                                palette().text_muted
                            }))
                            .child(if pending {
                                state.join(", ")
                            } else {
                                "clean".to_owned()
                            }),
                    )
                    .child(action("Open", Launch::Dir(r.path.clone()), cx)),
            )
            .child(label(format!("{branch} · {commit}")).truncate())
    });
    list(
        "Repositories",
        s.repos.len(),
        "No git repositories found.",
        lines.collect(),
        more,
    )
}

/// One line per listening port, however many addresses it listens on.
#[derive(Debug, PartialEq, Eq)]
struct Port {
    number: u16,
    process: String,
    reach: String,
}

fn open_ports(s: &Snapshot) -> Vec<Port> {
    let mut by_port: BTreeMap<(u16, &str, &str), Vec<&str>> = BTreeMap::new();
    for l in &s.listeners {
        let process = l.process.as_deref().unwrap_or_default();
        let addrs = by_port.entry((l.port, &l.proto, process)).or_default();
        if !addrs.contains(&l.addr.as_str()) {
            addrs.push(&l.addr);
        }
    }
    by_port
        .into_iter()
        .map(|((port, proto, process), addrs)| {
            let any = |a: &&str| matches!(*a, "0.0.0.0" | "::" | "*");
            let local = |a: &&str| a.starts_with("127.") || *a == "::1";
            let reach = if addrs.iter().any(any) {
                "all addresses".to_owned()
            } else if addrs.iter().all(local) {
                "this VM only".to_owned()
            } else {
                addrs.join(", ")
            };
            Port {
                number: port,
                process: process.to_owned(),
                reach: if proto.starts_with("udp") {
                    format!("udp · {reach}")
                } else {
                    reach
                },
            }
        })
        .collect()
}

fn ports(s: &Snapshot, expanded: &HashSet<List>, cx: &mut Context<AppView>) -> Div {
    let rows = open_ports(s);
    let total = rows.len();
    let (rows, more) = capped(List::Ports, rows, expanded, cx);
    let lines = rows.into_iter().map(|p| {
        line()
            .child(
                div()
                    .w(px(56.))
                    .flex_shrink_0()
                    .font_family(MONO)
                    .child(p.number.to_string()),
            )
            .child(div().flex_1().min_w_0().truncate().child(p.process))
            .child(label(p.reach).max_w(gpui::relative(0.6)).truncate())
    });
    list(
        "Listening ports",
        total,
        "Nothing is listening.",
        lines.collect(),
        more,
    )
}

/// Whether the event is only a shell starting or ending, which says nothing about the work.
fn only_a_shell(e: &TimelineEntry) -> bool {
    e.data["cmdline"].as_str().is_some_and(|cmd| {
        let name = cmd.rsplit('/').next().unwrap_or(cmd);
        let name = name.trim_start_matches('-').trim_end();
        matches!(name, "bash" | "sh" | "zsh" | "fish" | "dash" | "ksh")
    })
}

/// The newest few events, told as the Timeline tells them, without the shells among them.
fn activity(recent: &[TimelineEntry], cx: &mut Context<AppView>) -> Div {
    let rows: Vec<Div> = recent
        .iter()
        .filter(|e| !only_a_shell(e))
        .take(6)
        .map(|e| {
            let r = describe(e);
            line().child(time_cell(&r)).child(marker(&r)).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(sentence(&r)),
            )
        })
        .collect();
    let timeline = div()
        .id("overview-timeline")
        .cursor_pointer()
        .text_size(text::META)
        .text_color(rgb(palette().accent))
        .hover(|s| s.text_color(rgb(palette().accent_hover)))
        .child("Timeline")
        .on_click(cx.listener(|this, _, window, cx| {
            this.select_tab(Tab::Timeline, window, cx);
        }));
    panel("Latest activity")
        .child(
            heading("Latest activity", None)
                .child(div().flex_1())
                .child(timeline),
        )
        .child(if rows.is_empty() {
            label("Nothing recorded yet.")
        } else {
            div().flex().flex_col().children(rows)
        })
}

/// Every process, the newest first.
fn processes(s: &Snapshot, expanded: &HashSet<List>, cx: &mut Context<AppView>) -> Div {
    let mut procs: Vec<_> = s.processes.iter().collect();
    procs.sort_by_key(|p| std::cmp::Reverse(p.started_at));
    let (procs, more) = capped(List::Processes, procs, expanded, cx);
    let rows: Vec<Vec<String>> = procs
        .iter()
        .map(|p| {
            vec![
                p.pid.to_string(),
                duration(Utc::now().timestamp() - p.started_at),
                p.cwd.clone().unwrap_or_default(),
                p.cmdline.clone(),
            ]
        })
        .collect();
    panel("Processes")
        .child(heading("Processes", Some(s.processes.len())))
        .child(if rows.is_empty() {
            label("No processes.")
        } else {
            table(
                &[
                    col("PID", 80.),
                    col("Running", 90.),
                    mono("Directory", 220.),
                    mono("Command", 0.),
                ],
                rows,
            )
        })
        .children(more)
}

/// A card for one part of the Overview.
fn panel(title: &'static str) -> Div {
    card()
        .debug_selector(move || format!("overview: {title}"))
        .p(space::L)
        .gap(space::S)
}

/// A card's title, and how many rows its list has.
fn heading(title: &'static str, count: Option<usize>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(space::S)
        .child(
            div()
                .flex_shrink_0()
                .text_size(text::SECTION)
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(count.map(count_badge))
}

/// A card of `rows`, or `empty` when there are none.
fn list(
    title: &'static str,
    total: usize,
    empty: &'static str,
    rows: Vec<Div>,
    more: Option<AnyElement>,
) -> Div {
    panel(title)
        .child(heading(title, Some(total)))
        .child(if rows.is_empty() {
            label(empty)
        } else {
            div().flex().flex_col().children(rows)
        })
        .children(more)
}

/// A small button at the end of a row that opens a shell for it.
fn action(
    what: &'static str,
    launch: Launch,
    cx: &mut Context<AppView>,
) -> impl IntoElement + use<> {
    let id = format!("{what}: {}", launch.title());
    div()
        .id(gpui::SharedString::from(id.clone()))
        .debug_selector(move || id)
        .h(px(22.))
        .px(px(7.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .rounded(radius::S)
        .cursor_pointer()
        .text_size(text::META)
        .text_color(rgb(palette().accent))
        .bg(tint(palette().accent))
        .hover(|s| s.bg(rgb(palette().hover)))
        .child(what)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.launch(launch.clone(), window, cx);
        }))
}

/// One row of a list.
fn line() -> Div {
    div().h(px(30.)).flex().items_center().gap(space::S)
}

fn since(unix: i64) -> String {
    format!("{} ago", ago(Utc::now().timestamp() - unix))
}

fn gb(kb: u64) -> String {
    const GIB: u64 = 1_048_576;
    format!("{}.{}G", kb / GIB, kb % GIB * 10 / GIB)
}

#[cfg(test)]
mod tests {
    use vmdesk_proto::Listener;

    use super::*;

    #[test]
    fn shells_alone_are_not_activity() {
        let event = |cmdline: &str| TimelineEntry {
            source: "ssh".into(),
            seq: 1,
            ts: Utc::now(),
            kind: "process_exited".into(),
            data: serde_json::json!({ "cmdline": cmdline }),
        };
        assert!(only_a_shell(&event("-bash")));
        assert!(only_a_shell(&event("/usr/bin/zsh")));
        assert!(!only_a_shell(&event("bash deploy.sh")));
        assert!(!only_a_shell(&event("opencode")));
    }

    #[test]
    fn a_port_is_one_line_that_says_who_can_reach_it() {
        let on = |addr: &str, port, process: &str| Listener {
            proto: "tcp".into(),
            addr: addr.into(),
            port,
            pid: None,
            process: Some(process.into()),
        };
        let s = Snapshot {
            listeners: vec![
                on("127.0.0.1", 5432, "postgres"),
                on("::1", 5432, "postgres"),
                on("0.0.0.0", 22, "sshd"),
                on("::", 22, "sshd"),
                on("10.0.0.5", 8080, "api"),
            ],
            ..Snapshot::default()
        };
        let shown: Vec<_> = open_ports(&s)
            .into_iter()
            .map(|p| (p.number, p.process, p.reach))
            .collect();
        let row = |port, process: &str, reach: &str| (port, process.to_owned(), reach.to_owned());
        assert_eq!(
            shown,
            [
                row(22, "sshd", "all addresses"),
                row(5432, "postgres", "this VM only"),
                row(8080, "api", "10.0.0.5"),
            ]
        );
    }
}
