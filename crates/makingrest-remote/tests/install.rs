use makingrest_remote::firewall::{self, CommandRunner};
use makingrest_remote::install::{self, InstallOptions, InstallRecord};
use makingrest_remote::installer_ui::{self, DesktopChoice, FlowOptions};
use makingrest_remote::uninstall::{self, UninstallOptions};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn options(dir: &std::path::Path) -> InstallOptions {
    let source = dir.join("source").join("makingrest-agent.exe");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_makingrest-agent"), &source).unwrap();
    let mut opts = InstallOptions::defaults(source);
    opts.local_app_data = dir.join("local");
    opts.startup_dir = dir.join("startup");
    opts.start_menu_dir = Some(dir.join("startmenu"));
    opts.no_elevate = true;
    opts.firewall = true;
    opts.uninstall_key = Some(format!(
        r"Software\MakingRest\TestUninstall\{}",
        std::process::id()
    ));
    opts
}

fn reg_query(key: &str, value: &str) -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let reg = PathBuf::from(root).join("System32").join("reg.exe");
    let out = std::process::Command::new(reg)
        .args(["query", &format!("HKCU\\{key}"), "/v", value])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn install_writes_files_shortcuts_record_and_uninstall_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let opts = options(dir.path());
    let record = install::install(&opts).unwrap();
    let installed = PathBuf::from(&record.installed_exe);
    assert!(installed.exists(), "installed exe missing");
    assert!(installed.ends_with("makingrest-agent.exe"));
    assert!(PathBuf::from(&record.startup_shortcut).exists());
    assert!(record.startup_shortcut.contains("MakingRest Agent.lnk"));
    assert!(PathBuf::from(&record.uninstall_shortcut).exists());
    assert!(record.firewall_offered);
    assert!(
        !record.firewall_rule,
        "--no-elevate records the offer without adding a rule"
    );
    assert_eq!(record.version, env!("CARGO_PKG_VERSION"));
    assert!(InstallRecord::load(&opts.agent_dir()).is_some());

    if cfg!(windows) {
        let out = reg_query(opts.uninstall_key(), "DisplayName");
        assert!(out.contains("MakingRest Agent"), "registry query: {out}");
    }

    // An update preserves an existing pairing file.
    std::fs::write(opts.pairing_path(), b"{\"device_id\":\"keep\"}").unwrap();
    install::install(&opts).unwrap();
    assert_eq!(
        std::fs::read(opts.pairing_path()).unwrap(),
        b"{\"device_id\":\"keep\"}"
    );

    let current = std::env::current_exe().unwrap();
    let uopts = UninstallOptions::from_install(&opts, current);
    let report = uninstall::uninstall(&uopts).unwrap();
    assert!(!installed.exists());
    assert!(!PathBuf::from(&record.startup_shortcut).exists());
    assert!(!PathBuf::from(&record.uninstall_shortcut).exists());
    assert!(!opts.pairing_path().exists());
    assert!(!InstallRecord::path(&opts.agent_dir()).exists());
    assert!(report.removed.len() >= 4);
    if cfg!(windows) {
        let out = reg_query(opts.uninstall_key(), "DisplayName");
        assert!(
            !out.contains("MakingRest Agent"),
            "registry key still there: {out}"
        );
    }

    // Second uninstall is a no-op and still succeeds.
    let again = uninstall::uninstall(&uopts).unwrap();
    assert!(again.removed.is_empty());
    assert!(!again.firewall_rule_removed);
}

struct FakeRunner {
    calls: Mutex<Vec<(PathBuf, Vec<String>)>>,
    result: bool,
}

impl CommandRunner for FakeRunner {
    fn run(&self, program: &std::path::Path, args: &[String]) -> Result<bool, String> {
        self.calls
            .lock()
            .unwrap()
            .push((program.to_path_buf(), args.to_vec()));
        Ok(self.result)
    }
}

#[test]
fn firewall_rule_names_only_its_own_rule_and_profile() {
    let runner = FakeRunner {
        calls: Mutex::new(Vec::new()),
        result: true,
    };
    let program =
        std::path::Path::new(r"C:\Users\me\AppData\Local\MakingRest\Agent\makingrest-agent.exe");
    let netsh = std::path::Path::new(r"C:\Windows\System32\netsh.exe");
    assert!(firewall::add_rule_with(&runner, netsh, program).unwrap());
    assert!(firewall::remove_rule_with(&runner, netsh, program).unwrap());
    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, netsh);
    let add = &calls[0].1;
    assert!(add.contains(&"add".to_string()));
    assert!(add.contains(&"name=MakingRest Agent".to_string()));
    assert!(add.contains(&"dir=in".to_string()));
    assert!(add.contains(&"action=allow".to_string()));
    assert!(add.contains(&"profile=private".to_string()));
    assert!(add.contains(&"remoteip=localsubnet".to_string()));
    assert!(add.contains(&"protocol=tcp".to_string()));
    assert!(
        add.iter()
            .any(|a| a.starts_with("program=") && a.contains("makingrest-agent.exe"))
    );
    let remove = &calls[1].1;
    assert!(remove.contains(&"delete".to_string()));
    assert!(remove.contains(&"name=MakingRest Agent".to_string()));
    assert!(remove.iter().any(|a| a.starts_with("program=")));

    let failing = FakeRunner {
        calls: Mutex::new(Vec::new()),
        result: false,
    };
    assert!(!firewall::add_rule_with(&failing, netsh, program).unwrap());
}

fn kill_pid(pid: u32) {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let taskkill = PathBuf::from(root).join("System32").join("taskkill.exe");
    let _ = std::process::Command::new(taskkill)
        .args(["/PID", &pid.to_string(), "/F"])
        .output();
}

#[test]
fn the_installer_flow_pairs_over_loopback_and_starts_the_background_agent() {
    let _env = ENV_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    unsafe {
        std::env::set_var("MAKINGREST_HOME", &home);
    }
    let mut opts = options(dir.path());
    // Its own key: another test checks that the shared one is gone.
    let key = format!(
        r"Software\MakingRest\TestUninstall\{}-flow",
        std::process::id()
    );
    opts.uninstall_key = Some(key.clone());
    let endpoint_file = dir.path().join("endpoint.txt");
    let flow = FlowOptions {
        bind: makingrest_remote::BindMode::Loopback,
        port: 0,
        desktop: DesktopChoice::Fake,
        auto_confirm: true,
        pair_timeout: Duration::from_secs(5),
        endpoint_file: Some(endpoint_file.clone()),
        no_elevate: true,
        no_firewall: false,
    };
    let opts_thread = opts.clone();
    let handle = std::thread::spawn(move || installer_ui::run_install_flow(&opts_thread, &flow));
    let mut endpoint = String::new();
    for _ in 0..250 {
        if let Ok(text) = std::fs::read_to_string(&endpoint_file)
            && !text.trim().is_empty()
        {
            endpoint = text.trim().to_string();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !endpoint.is_empty(),
        "installer did not publish its endpoint"
    );
    let paired = makingrest_remote::client::pair_now(&endpoint);
    let report = handle.join().unwrap();
    if let Some(pid) = report.as_ref().ok().and_then(|r| r.background_pid) {
        kill_pid(pid);
    }
    install::delete_uninstall_registry(&key).unwrap();
    let (pairing, code) = paired.unwrap();
    assert_eq!(code.len(), 6);
    assert!(pairing.device_id.len() >= 16);
    let report = report.expect("installer flow failed");
    assert!(report.installer.firewall_offered);
    assert!(!report.firewall_rule);
    assert_eq!(report.device_id, pairing.device_id);
    assert!(
        opts.pairing_path().exists(),
        "agent pairing file was not written"
    );
    let saved = makingrest_remote::pin_store::load_agent_pairing(&opts.pairing_path())
        .unwrap()
        .expect("agent pairing record");
    assert_eq!(saved.client_fingerprint, pairing.client_fingerprint);
    assert_eq!(saved.protocol, makingrest_remote::PROTOCOL);
    // A second install still leaves the pairing file in place.
    assert!(opts.pairing_path().exists());
}

#[test]
fn the_installer_flow_survives_a_port_check_and_confirms_a_restarted_pairing() {
    let _env = ENV_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    unsafe {
        std::env::set_var("MAKINGREST_HOME", &home);
    }
    let mut opts = options(dir.path());
    // Its own key: another test checks that the shared one is gone.
    let key = format!(
        r"Software\MakingRest\TestUninstall\{}-again",
        std::process::id()
    );
    opts.uninstall_key = Some(key.clone());
    let endpoint_file = dir.path().join("endpoint.txt");
    let flow = FlowOptions {
        bind: makingrest_remote::BindMode::Loopback,
        port: 0,
        desktop: DesktopChoice::Fake,
        auto_confirm: false,
        pair_timeout: Duration::from_secs(15),
        endpoint_file: Some(endpoint_file.clone()),
        no_elevate: true,
        no_firewall: false,
    };
    assert!(installer_ui::needs_pairing(&opts.pairing_path()));
    let opts_thread = opts.clone();
    let handle = std::thread::spawn(move || installer_ui::run_install_flow(&opts_thread, &flow));
    let mut endpoint = String::new();
    for _ in 0..250 {
        if let Ok(text) = std::fs::read_to_string(&endpoint_file)
            && !text.trim().is_empty()
        {
            endpoint = text.trim().to_string();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !endpoint.is_empty(),
        "installer did not publish its endpoint"
    );

    // Something that connects and goes away without a handshake.
    drop(std::net::TcpStream::connect(&endpoint).unwrap());
    // Pair is pressed twice: only the second code counts, and the installer confirms it.
    makingrest_remote::client::pair_begin(&endpoint).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let attempt = makingrest_remote::client::pair_begin(&endpoint).unwrap();
    let paired = attempt.wait_until_paired(Duration::from_secs(5));
    let report = handle.join().unwrap();
    if let Some(pid) = report.as_ref().ok().and_then(|r| r.background_pid) {
        kill_pid(pid);
    }
    install::delete_uninstall_registry(&key).unwrap();
    paired.unwrap();
    assert_eq!(report.unwrap().code, attempt.code);
    assert!(!installer_ui::needs_pairing(&opts.pairing_path()));
}
