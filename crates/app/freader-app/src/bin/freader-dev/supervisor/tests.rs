use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fast_timing() -> Timing {
    Timing {
        poll_interval: Duration::from_millis(5),
        debounce: Duration::from_millis(15),
        stop_timeout: Duration::from_millis(200),
    }
}

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "freader-dev-supervisor-{}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let source = root.join("crates/app/freader-app/src/main.rs");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(
            root.join("crates/app/freader-app/Cargo.toml"),
            "[package]\n",
        )
        .unwrap();
        fs::write(&source, "pub const VERSION: u8 = 1;").unwrap();
        Self { root }
    }

    fn source_path(&self) -> PathBuf {
        self.root.join("crates/app/freader-app/src/main.rs")
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Clone)]
struct Edit {
    after_polls: usize,
    path: PathBuf,
    content: String,
    applied: bool,
}

#[derive(Clone, Copy)]
struct ExitPlan {
    after_polls: usize,
    success: bool,
}

struct SpawnRecord {
    executable: PathBuf,
    payload: String,
    args: Vec<OsString>,
}

struct ChildState {
    id: u32,
    polls: usize,
    stop_at_poll: Option<usize>,
    stopped: bool,
    exited: bool,
    plan: Option<ExitPlan>,
    edits: Vec<Edit>,
}

#[derive(Default)]
struct Shared {
    build_calls: usize,
    spawns: Vec<SpawnRecord>,
    events: Vec<String>,
    children: Vec<Rc<RefCell<ChildState>>>,
    old_snapshot_present_after_restart: Option<bool>,
}

struct MockHost {
    root: PathBuf,
    built: PathBuf,
    build_plan: VecDeque<Result<String, String>>,
    exit_plans: VecDeque<Option<ExitPlan>>,
    first_child_edits: Vec<Edit>,
    edit_on_build_failure: Option<(PathBuf, String)>,
    next_pid: u32,
    shared: Rc<RefCell<Shared>>,
}

impl MockHost {
    fn new(workspace: &Workspace) -> (Self, Rc<RefCell<Shared>>) {
        let shared = Rc::new(RefCell::new(Shared::default()));
        let host = Self {
            root: workspace.root.clone(),
            built: workspace
                .root
                .join(".mock-build")
                .join(format!("freader{}", std::env::consts::EXE_SUFFIX)),
            build_plan: VecDeque::new(),
            exit_plans: VecDeque::new(),
            first_child_edits: Vec::new(),
            edit_on_build_failure: None,
            next_pid: 100,
            shared: shared.clone(),
        };
        (host, shared)
    }
}

impl Host for MockHost {
    fn build(&mut self, root: &Path) -> Result<PathBuf, String> {
        assert_eq!(root, self.root);
        let mut shared = self.shared.borrow_mut();
        shared.build_calls += 1;
        let number = shared.build_calls;
        let result =
            self.build_plan.pop_front().unwrap_or_else(|| Err("意外的额外构建".to_owned()));
        match result {
            Ok(payload) => {
                shared.events.push(format!("build:{number}:ok"));
                drop(shared);
                fs::create_dir_all(self.built.parent().unwrap()).unwrap();
                fs::write(&self.built, &payload).unwrap();
                Ok(self.built.clone())
            }
            Err(error) => {
                shared.events.push(format!("build:{number}:err"));
                drop(shared);
                if let Some((path, content)) = self.edit_on_build_failure.take() {
                    fs::write(path, content).unwrap();
                }
                Err(error)
            }
        }
    }

    fn spawn(
        &mut self,
        executable: &Path,
        root: &Path,
        arguments: &[OsString],
    ) -> io::Result<Box<dyn ManagedChild>> {
        assert_eq!(root, self.root);
        let payload = fs::read_to_string(executable)?;
        let id = self.next_pid;
        self.next_pid += 1;
        let state = Rc::new(RefCell::new(ChildState {
            id,
            polls: 0,
            stop_at_poll: None,
            stopped: false,
            exited: false,
            plan: self.exit_plans.pop_front().flatten(),
            edits: std::mem::take(&mut self.first_child_edits),
        }));
        let mut shared = self.shared.borrow_mut();
        shared.events.push(format!("spawn:{id}:{payload}"));
        shared.spawns.push(SpawnRecord {
            executable: executable.to_path_buf(),
            payload,
            args: arguments.to_vec(),
        });
        shared.children.push(state.clone());
        drop(shared);
        Ok(Box::new(MockChild {
            state,
            shared: self.shared.clone(),
        }))
    }
}

struct MockChild {
    state: Rc<RefCell<ChildState>>,
    shared: Rc<RefCell<Shared>>,
}

impl ManagedChild for MockChild {
    fn id(&self) -> u32 {
        self.state.borrow().id
    }

    fn try_wait(&mut self) -> io::Result<Option<ChildExit>> {
        let mut state = self.state.borrow_mut();
        state.polls += 1;
        let polls = state.polls;
        for edit in &mut state.edits {
            if !edit.applied && polls >= edit.after_polls {
                fs::write(&edit.path, &edit.content).unwrap();
                edit.applied = true;
            }
        }
        if state.stopped || state.exited {
            return Ok(Some(ChildExit {
                code: Some(0),
                success: true,
            }));
        }
        if state.polls == 1 {
            let previous_directory_exists = {
                let shared = self.shared.borrow();
                (shared.spawns.len() >= 2).then(|| {
                    let previous = &shared.spawns[shared.spawns.len() - 2];
                    previous.executable.parent().unwrap().exists()
                })
            };
            if let Some(exists) = previous_directory_exists {
                self.shared.borrow_mut().old_snapshot_present_after_restart = Some(exists);
            }
        }
        if let Some(plan) = state.plan
            && polls >= plan.after_polls
        {
            state.exited = true;
            return Ok(Some(ChildExit {
                code: Some(if plan.success { 0 } else { 1 }),
                success: plan.success,
            }));
        }
        Ok(None)
    }

    fn stop(&mut self, _timeout: Duration) -> io::Result<()> {
        let mut state = self.state.borrow_mut();
        if !state.stopped {
            state.stopped = true;
            state.stop_at_poll = Some(state.polls);
            self.shared.borrow_mut().events.push(format!("stop:{}", state.id));
        }
        Ok(())
    }
}

fn run_session(host: &mut MockHost, workspace: &Workspace, args: &[&str]) -> Result<(), String> {
    run_with_timing(
        host,
        &workspace.root,
        args.iter().map(OsString::from).collect(),
        fast_timing(),
    )
}

#[test]
fn hot_rebuild_restarts_new_snapshot_and_forwards_reader_arguments() {
    let workspace = Workspace::new();
    let (mut host, shared) = MockHost::new(&workspace);
    host.build_plan.extend([Ok("v1".to_owned()), Ok("v2".to_owned())]);
    host.exit_plans.extend([
        None,
        Some(ExitPlan {
            after_polls: 8,
            success: true,
        }),
    ]);
    host.first_child_edits.push(Edit {
        after_polls: 2,
        path: workspace.source_path(),
        content: "pub const VERSION: u8 = 2;".to_owned(),
        applied: false,
    });

    run_session(&mut host, &workspace, &["第一份.pdf", "second.pdf"]).unwrap();

    let shared = shared.borrow();
    assert_eq!(shared.build_calls, 2);
    assert_eq!(shared.spawns.len(), 2);
    assert_eq!(shared.spawns[0].payload, "v1");
    assert_eq!(shared.spawns[1].payload, "v2");
    assert_eq!(
        shared.spawns[1].args,
        [OsString::from("第一份.pdf"), OsString::from("second.pdf")]
    );
    assert_ne!(shared.spawns[0].executable, shared.spawns[1].executable);
    assert_eq!(
        shared.spawns[0].executable.parent().unwrap().parent().unwrap(),
        shared.spawns[1].executable.parent().unwrap().parent().unwrap()
    );
    assert!(!shared.spawns[0].executable.exists());
    assert!(!shared.spawns[1].executable.exists());
    assert_eq!(shared.old_snapshot_present_after_restart, Some(false));
    assert_eq!(shared.events.len(), 5, "{:?}", shared.events);
    assert!(shared.children[0].borrow().stopped);
    assert!(shared.children[0].borrow().stop_at_poll.unwrap() >= 2);
    assert!(!shared.children[1].borrow().stopped);
}

#[test]
fn failed_build_keeps_previous_reader_until_the_next_fix() {
    let workspace = Workspace::new();
    let (mut host, shared) = MockHost::new(&workspace);
    host.build_plan.extend([
        Ok("v1".to_owned()),
        Err("类型错误".to_owned()),
        Ok("v3".to_owned()),
    ]);
    host.exit_plans.extend([
        None,
        Some(ExitPlan {
            after_polls: 8,
            success: true,
        }),
    ]);
    host.first_child_edits.extend([
        Edit {
            after_polls: 1,
            path: workspace.source_path(),
            content: "broken".to_owned(),
            applied: false,
        },
        Edit {
            after_polls: 13,
            path: workspace.source_path(),
            content: "fixed".to_owned(),
            applied: false,
        },
    ]);

    run_session(&mut host, &workspace, &[]).unwrap();

    let shared = shared.borrow();
    assert_eq!(shared.build_calls, 3);
    assert_eq!(shared.spawns.len(), 2);
    assert_eq!(shared.spawns[0].payload, "v1");
    assert_eq!(shared.spawns[1].payload, "v3");
    assert!(shared.children[0].borrow().stop_at_poll.unwrap() > 13);
    let stop = shared.events.iter().position(|event| event.starts_with("stop:")).unwrap();
    let fixed_build = shared.events.iter().position(|event| event == "build:3:ok").unwrap();
    assert!(fixed_build < stop, "{:?}", shared.events);
}

#[test]
fn initial_build_failure_recovers_when_a_change_arrives() {
    let workspace = Workspace::new();
    let (mut host, shared) = MockHost::new(&workspace);
    host.build_plan
        .extend([Err("首次编译失败".to_owned()), Ok("v-fixed".to_owned())]);
    host.edit_on_build_failure = Some((workspace.source_path(), "fixed".to_owned()));
    host.exit_plans.extend([Some(ExitPlan {
        after_polls: 8,
        success: true,
    })]);

    run_session(&mut host, &workspace, &[]).unwrap();

    let shared = shared.borrow();
    assert_eq!(shared.build_calls, 2);
    assert_eq!(shared.spawns.len(), 1);
    assert_eq!(shared.spawns[0].payload, "v-fixed");
}

#[test]
fn snapshot_copies_platform_pdfium_library_next_to_executable() {
    let workspace = Workspace::new();
    let source = workspace.root.join(".mock-build/freader.exe");
    let library_name = if cfg!(windows) {
        "pdfium.dll"
    } else {
        "libpdfium.so"
    };
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, "reader").unwrap();
    fs::write(source.parent().unwrap().join(library_name), "pdfium").unwrap();
    let run_directory = workspace.root.join("target/freader-dev/session-test");

    let snapshot = make_snapshot(&source, &run_directory, 0).unwrap();

    assert_eq!(snapshot, run_directory.join("gen-0"));
    assert_eq!(fs::read(snapshot.join("freader.exe")).unwrap(), b"reader");
    assert_eq!(fs::read(snapshot.join(library_name)).unwrap(), b"pdfium");
    fs::remove_dir_all(run_directory).unwrap();
}
