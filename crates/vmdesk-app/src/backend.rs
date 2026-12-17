//! Everything off the UI thread. The database and SSH code run on tokio; GPUI has its own
//! executor, so each operation is spawned on the tokio runtime and its join handle is
//! awaited from a GPUI task.

use std::collections::HashMap;
use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context as _;
use tokio::runtime::Handle;
use vmdesk_collect::agent_install;
use vmdesk_collect::work::{CurrentWork, current_work};
use vmdesk_core::{
    CredentialRef, EndpointKind, Error as CoreError, Hop, HostKey, HostKeyStore, Vm, VmId, VmStatus,
};
use vmdesk_db::{
    AgentRecord, Db, EndpointInput, ListFilter, NewVm, Note, NoteId, SearchHit, SessionId, VmPatch,
    WorkSession,
};
use vmdesk_proto::Snapshot;
use vmdesk_reach::Monitor;
use vmdesk_transport::{SshSession, Transport};

use crate::timeline_view::{TimelineSlice, TimelineWindow};

/// Work sessions shown in the sessions tab.
const SESSION_LIMIT: u32 = 100;
/// Search hits shown, newest first.
pub const SEARCH_LIMIT: u32 = 100;

#[derive(Clone)]
pub struct Backend {
    rt: Handle,
    pub db: Db,
    pub data_dir: PathBuf,
    /// Whether the app connects to VMs on its own (checks, polls, refreshing the open
    /// VM). Off with `VMDESK_NO_BACKGROUND`, for demos of a database of fictional VMs.
    pub background: bool,
    /// The shell a terminal on this computer runs: `$SHELL`.
    pub local_shell: OsString,
}

/// Where a terminal's shell runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    /// The computer the app runs on.
    Local,
    Vm(VmId),
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local => f.write_str("local"),
            Self::Vm(id) => id.fmt(f),
        }
    }
}

/// What the VM list needs, loaded in one go.
pub struct Inventory {
    pub vms: Vec<Vm>,
    pub status: HashMap<VmId, VmStatus>,
    /// The current-work line of each VM whose latest snapshot shows something to anchor on.
    pub work: HashMap<VmId, String>,
}

/// How a new VM logs in.
pub enum Auth {
    Agent,
    KeyFile(PathBuf),
    /// Stored in the OS keychain; the database keeps only the entry name.
    Password(String),
    /// Editing a password VM without typing a new one.
    KeepPassword,
}

/// A VM entered in the "Add VM" form.
pub struct NewVmSpec {
    pub name: String,
    pub address: String,
    pub port: u16,
    pub user: String,
    pub via: Option<VmId>,
    pub auth: Auth,
}

/// A host key that blocks the connection, for the user to decide on. `vm` is the
/// machine whose key it is: the VM itself or one of its jump hosts.
#[derive(Clone)]
pub enum KeyProblem {
    /// Never seen: trust it after checking the fingerprint.
    Unknown {
        vm: VmId,
        name: String,
        key: HostKey,
        /// Whether `~/.ssh/known_hosts` has this same key for the address (`None`: no entry).
        known_hosts_match: Option<bool>,
    },
    /// Different from the trusted one: only forget the old key if the VM was reinstalled.
    Changed {
        vm: VmId,
        name: String,
        expected: String,
        offered: String,
    },
}

/// The detail pane's data for one VM.
pub struct Detail {
    pub snapshot: Option<Snapshot>,
    pub timeline: TimelineSlice,
    /// The VM's agent, once one has answered a sync. Its state is in the VM's status.
    pub agent: Option<AgentRecord>,
    /// Newest first.
    pub sessions: Vec<WorkSession>,
    /// Newest first.
    pub notes: Vec<Note>,
    /// What the latest snapshot and session say you were doing; `None` before the first
    /// snapshot.
    pub work: Option<CurrentWork>,
}

impl Backend {
    pub fn new(rt: Handle, db: Db, data_dir: PathBuf) -> Self {
        Self {
            rt,
            db,
            data_dir,
            background: true,
            local_shell: std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()),
        }
    }

    /// The runtime the background work runs on, for long-lived tasks such as terminals.
    pub(crate) fn handle(&self) -> Handle {
        self.rt.clone()
    }

    /// Runs `fut` on tokio; the returned future can be awaited from any executor.
    fn run<T, F>(&self, fut: F) -> impl Future<Output = anyhow::Result<T>> + use<T, F>
    where
        T: Send + 'static,
        F: Future<Output = anyhow::Result<T>> + Send + 'static,
    {
        let handle = self.rt.spawn(fut);
        async move { handle.await.context("background task panicked")? }
    }

    /// Starts the reachability monitor and the snapshot poller for the app's lifetime.
    pub fn start_background(&self) {
        if !self.background {
            return;
        }
        let db = self.db.clone();
        self.rt.spawn(async move {
            if let Err(e) = Monitor::new(db).run(|_| {}).await {
                tracing::error!(error = %e, "reachability monitor stopped");
            }
        });
        let db = self.db.clone();
        self.rt.spawn(async move {
            if let Err(e) = vmdesk_collect::remote::poll_forever(&db).await {
                tracing::error!(error = %e, "snapshot poller stopped");
            }
        });
    }

    pub fn inventory(&self) -> impl Future<Output = anyhow::Result<Inventory>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let vms = db.list_vms(&ListFilter::default()).await?;
            let mut work = HashMap::new();
            for vm in &vms {
                match work_line(&db, vm.id).await {
                    Ok(Some(line)) => {
                        work.insert(vm.id, line);
                    }
                    Ok(None) => {}
                    // One unreadable snapshot must not stop the list updating.
                    Err(e) => tracing::debug!(vm = %vm.name, error = %e, "no current-work line"),
                }
            }
            Ok(Inventory {
                vms,
                status: db.all_status().await?,
                work,
            })
        })
    }

    /// `vm`'s detail, with the events of `window` for the Timeline tab.
    pub fn detail(
        &self,
        vm: VmId,
        window: TimelineWindow,
    ) -> impl Future<Output = anyhow::Result<Detail>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            // One more each side than the window holds, to tell whether more exist.
            let events = match &window {
                TimelineWindow::Latest { count } => db.timeline(vm, count + 1, None).await?,
                TimelineWindow::Around {
                    hit, newer, older, ..
                } => db.timeline_around(vm, hit, newer + 1, older + 1).await?,
            };
            let snapshot = db.latest_snapshot(vm).await?;
            let sessions = db.sessions(vm, SESSION_LIMIT).await?;
            let notes = db.notes(vm).await?;
            Ok(Detail {
                work: snapshot
                    .as_ref()
                    .map(|s| current_work(s, sessions.first(), &notes)),
                snapshot,
                timeline: TimelineSlice::new(window, events),
                agent: db.agent(vm).await?,
                sessions,
                notes,
            })
        })
    }

    /// The latest snapshot of every machine in `vms` that has one.
    pub fn snapshots(
        &self,
        vms: Vec<VmId>,
    ) -> impl Future<Output = anyhow::Result<HashMap<VmId, Snapshot>>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let mut found = HashMap::new();
            for vm in vms {
                if let Some(snapshot) = db.latest_snapshot(vm).await? {
                    found.insert(vm, snapshot);
                }
            }
            Ok(found)
        })
    }

    /// Adds a note to `vm`'s latest work session, as `vmdesk note` does, or to none when
    /// the VM has no session yet.
    pub fn add_note(
        &self,
        vm: VmId,
        body: String,
    ) -> impl Future<Output = anyhow::Result<Note>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let session = db.latest_session(vm).await?;
            Ok(db.add_note(vm, session.map(|s| s.id), &body).await?)
        })
    }

    pub fn delete_note(&self, id: NoteId) -> impl Future<Output = anyhow::Result<()>> + use<> {
        let db = self.db.clone();
        self.run(async move { Ok(db.delete_note(id).await?) })
    }

    /// Sets a session's title; an empty one clears it.
    pub fn rename_session(
        &self,
        id: SessionId,
        title: String,
    ) -> impl Future<Output = anyhow::Result<()>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            db.rename_session(id, &title).await?;
            Ok(())
        })
    }

    /// Events on every VM matching `query`, newest first, at most [`SEARCH_LIMIT`].
    /// `None` when the query has no letter or digit to search for.
    pub fn search(
        &self,
        query: String,
    ) -> impl Future<Output = anyhow::Result<Option<Vec<SearchHit>>>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            match db.search(&query, None, SEARCH_LIMIT).await {
                Ok(hits) => Ok(Some(hits)),
                Err(vmdesk_db::Error::Invalid(_)) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
    }

    /// Route and SSH check for one VM, stored like the monitor's.
    pub fn check(&self, vm: VmId) -> impl Future<Output = anyhow::Result<()>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            Monitor::new(db).check_now(Some(&[vm])).await?;
            Ok(())
        })
    }

    /// Collects and stores a fresh snapshot of `vm`.
    pub fn collect(&self, vm: VmId) -> impl Future<Output = anyhow::Result<()>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let (target, transport, session) = connect(&db, vm).await?;
            let res = vmdesk_collect::remote::collect_from(&db, session.as_ref(), &target).await;
            transport.close_all().await;
            res?;
            Ok(())
        })
    }

    /// Uploads the agent build ([`agent_install::read_binary`]) to `vm`, starts it and
    /// syncs once. Installs and upgrades alike.
    pub fn install_agent(&self, vm: VmId) -> impl Future<Output = anyhow::Result<String>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let binary = agent_install::read_binary(None)?;
            let (target, transport, session) = connect(&db, vm).await?;
            let done = agent_install::install(&db, session.as_ref(), vm, &binary).await;
            transport.close_all().await;
            let done = done?;
            let version = db.agent(vm).await?.map_or_default(|a| a.version);
            Ok(format!(
                "agent {version} running on {} under {}",
                target.name, done.supervisor
            ))
        })
    }

    /// Stops and removes `vm`'s agent. Its history on this laptop is kept.
    pub fn uninstall_agent(
        &self,
        vm: VmId,
    ) -> impl Future<Output = anyhow::Result<String>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let (target, transport, session) = connect(&db, vm).await?;
            let done = agent_install::uninstall(&db, session.as_ref(), vm).await;
            transport.close_all().await;
            done?;
            Ok(format!(
                "removed the agent from {}; its history is kept",
                target.name
            ))
        })
    }

    /// Connects without trusting anything new, to find out which host key is in the way.
    /// `None` when the connection works (or fails for another reason).
    pub fn host_key_problem(
        &self,
        vm: VmId,
    ) -> impl Future<Output = anyhow::Result<Option<KeyProblem>>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let all = db.list_vms(&ListFilter::default()).await?;
            let target = all
                .iter()
                .find(|v| v.id == vm)
                .cloned()
                .context("VM no longer exists")?;
            let id_of = |name: &str| all.iter().find(|v| v.name == name).map(|v| v.id);
            let inventory = all.iter().map(|v| (v.id, v.clone())).collect();
            let transport = Transport::new(Arc::new(db.clone()) as Arc<dyn HostKeyStore>);
            let res = transport.session(&target, &inventory).await;
            transport.close_all().await;
            Ok(match res {
                Err(CoreError::UnknownHostKey {
                    vm: name,
                    key_type,
                    fingerprint,
                }) => {
                    let owner = all.iter().find(|v| v.name == name);
                    let known_hosts_match = owner
                        .and_then(|v| v.endpoints.first())
                        .and_then(|ep| known_hosts_fingerprints(&ep.address, ep.port))
                        .map(|fps| fps.contains(&fingerprint));
                    owner.map(|v| KeyProblem::Unknown {
                        vm: v.id,
                        name,
                        key: HostKey {
                            key_type,
                            fingerprint,
                        },
                        known_hosts_match,
                    })
                }
                Err(CoreError::HostKeyChanged {
                    vm: name,
                    expected,
                    offered,
                }) => id_of(&name).map(|id| KeyProblem::Changed {
                    vm: id,
                    name,
                    expected,
                    offered,
                }),
                _ => None,
            })
        })
    }

    /// Stores exactly `key` as trusted for `vm` (the key the user was shown).
    pub fn trust_host_key(
        &self,
        vm: VmId,
        key: HostKey,
    ) -> impl Future<Output = anyhow::Result<()>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            db.trust_host_key(vm, &key).await?;
            Ok(())
        })
    }

    /// Removes `vm`'s trusted keys, after a reinstall changed them.
    pub fn forget_host_keys(&self, vm: VmId) -> impl Future<Output = anyhow::Result<()>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            db.forget_host_keys(vm).await?;
            Ok(())
        })
    }

    /// Adds a VM and, for password logins, stores the password in the keychain.
    pub fn add_vm(&self, spec: NewVmSpec) -> impl Future<Output = anyhow::Result<VmId>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let credential = match &spec.auth {
                Auth::KeyFile(path) => {
                    anyhow::ensure!(path.is_file(), "no key file at {}", path.display());
                    CredentialRef::KeyFile(path.clone())
                }
                Auth::Agent | Auth::Password(_) | Auth::KeepPassword => CredentialRef::SshAgent,
            };
            let paths = spec
                .via
                .map(|via| vec![vec![Hop::Jump { via }, Hop::Direct]]);
            let vm = db
                .create_vm(NewVm {
                    name: spec.name,
                    username: spec.user,
                    credential,
                    endpoints: vec![EndpointInput {
                        address: spec.address,
                        port: spec.port,
                        kind: EndpointKind::default(),
                        bind_interface: None,
                    }],
                    paths,
                    tags: vec![],
                    favourite: false,
                })
                .await?;
            if let Auth::Password(password) = &spec.auth {
                // Same scheme as `vmdesk set-password`: one entry per VM, named by its id.
                let entry = vm.id.to_string();
                vmdesk_transport::keychain::set_password(&entry, password).await?;
                db.update_vm(
                    vm.id,
                    VmPatch {
                        credential: Some(CredentialRef::KeyChain(entry)),
                        ..VmPatch::default()
                    },
                )
                .await?;
            }
            Ok(vm.id)
        })
    }

    /// Saves an edited VM. Connection details are only sent when they changed, so editing
    /// the user of an imported VM leaves its imported endpoint and path alone.
    pub fn update_vm(
        &self,
        id: VmId,
        spec: NewVmSpec,
        endpoint_changed: bool,
        via_changed: bool,
    ) -> impl Future<Output = anyhow::Result<()>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let current = db.get_vm(id).await?;
            let old_entry = match &current.credential {
                CredentialRef::KeyChain(e) => Some(e.clone()),
                _ => None,
            };
            let credential = match spec.auth {
                Auth::KeepPassword => None,
                Auth::Agent => Some(CredentialRef::SshAgent),
                Auth::KeyFile(path) => {
                    anyhow::ensure!(path.is_file(), "no key file at {}", path.display());
                    Some(CredentialRef::KeyFile(path))
                }
                Auth::Password(password) => {
                    let entry = old_entry.clone().unwrap_or_else(|| id.to_string());
                    vmdesk_transport::keychain::set_password(&entry, &password).await?;
                    Some(CredentialRef::KeyChain(entry))
                }
            };
            let dropping_password = credential
                .as_ref()
                .is_some_and(|c| !matches!(c, CredentialRef::KeyChain(_)));
            db.update_vm(
                id,
                VmPatch {
                    name: Some(spec.name),
                    username: Some(spec.user),
                    credential,
                    endpoints: endpoint_changed.then(|| {
                        vec![EndpointInput {
                            address: spec.address,
                            port: spec.port,
                            kind: EndpointKind::default(),
                            bind_interface: None,
                        }]
                    }),
                    paths: via_changed.then(|| match spec.via {
                        Some(via) => vec![vec![Hop::Jump { via }, Hop::Direct]],
                        None => vec![vec![Hop::Direct]],
                    }),
                    ..VmPatch::default()
                },
            )
            .await?;
            if let (true, Some(entry)) = (dropping_password, old_entry) {
                vmdesk_transport::keychain::delete_password(&entry).await?;
            }
            Ok(())
        })
    }

    pub fn set_favourite(
        &self,
        vm: VmId,
        favourite: bool,
    ) -> impl Future<Output = anyhow::Result<()>> + use<> {
        let db = self.db.clone();
        self.run(async move {
            let patch = VmPatch {
                favourite: Some(favourite),
                ..VmPatch::default()
            };
            db.update_vm(vm, patch).await?;
            Ok(())
        })
    }

    /// Removes a VM with its keychain password and terminal files. Fails while another
    /// VM uses it as a jump host.
    pub fn remove_vm(&self, vm: VmId) -> impl Future<Output = anyhow::Result<String>> + use<> {
        let (db, dir) = (self.db.clone(), self.data_dir.join("ssh"));
        self.run(async move {
            let target = db.get_vm(vm).await?;
            db.delete_vm(vm).await?;
            if let CredentialRef::KeyChain(entry) = &target.credential {
                vmdesk_transport::keychain::delete_password(entry).await?;
            }
            for ext in ["conf", "askpass"] {
                let _ = std::fs::remove_file(dir.join(format!("{vm}.{ext}")));
            }
            Ok(format!("removed {}", target.name))
        })
    }

    /// Opens the configured terminal with `ssh` to `vm` over its connection path.
    pub fn open_terminal(&self, vm: VmId) -> impl Future<Output = anyhow::Result<String>> + use<> {
        let (db, dir) = (self.db.clone(), self.data_dir.clone());
        self.run(async move {
            let all = db.list_vms(&ListFilter::default()).await?;
            let target = all
                .iter()
                .find(|v| v.id == vm)
                .context("VM no longer exists")?;
            crate::terminal::open(target, &all, &dir)
        })
    }
}

/// `vm`'s current-work line, when its latest snapshot shows something to anchor on.
async fn work_line(db: &Db, vm: VmId) -> anyhow::Result<Option<String>> {
    let Some(snapshot) = db.latest_snapshot(vm).await? else {
        return Ok(None);
    };
    let session = db.latest_session(vm).await?;
    let work = current_work(&snapshot, session.as_ref(), &[]);
    Ok(work.anchor.is_some().then(|| work.line()))
}

/// A session to `vm` over its path, trusting no new host keys. Close the transport when
/// done.
pub(crate) async fn connect(db: &Db, vm: VmId) -> anyhow::Result<(Vm, Transport, Arc<SshSession>)> {
    let all = db.list_vms(&ListFilter::default()).await?;
    let target = all
        .iter()
        .find(|v| v.id == vm)
        .cloned()
        .context("VM no longer exists")?;
    let inventory = all.into_iter().map(|v| (v.id, v)).collect();
    let transport = Transport::new(Arc::new(db.clone()) as Arc<dyn HostKeyStore>);
    match transport.session(&target, &inventory).await {
        Ok(session) => Ok((target, transport, session)),
        Err(e) => {
            // Jump hosts reached on the way stay open otherwise.
            transport.close_all().await;
            Err(e.into())
        }
    }
}

/// Fingerprints `~/.ssh/known_hosts` holds for `address` (`ssh-keygen -lF`), or `None`
/// when it has no entry or `ssh-keygen` is missing.
fn known_hosts_fingerprints(address: &str, port: u16) -> Option<Vec<String>> {
    let host = if port == 22 {
        address.to_owned()
    } else {
        format!("[{address}]:{port}")
    };
    let out = std::process::Command::new("ssh-keygen")
        .args(["-lF", &host])
        .output()
        .ok()?;
    let fps: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_whitespace().nth(2).map(str::to_owned))
        .collect();
    (!fps.is_empty()).then_some(fps)
}
