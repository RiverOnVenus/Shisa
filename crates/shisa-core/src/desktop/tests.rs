use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

struct Fixture {
    dir: PathBuf,
    env: Env,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn fixture(name: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("shisa-desktop-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let data = dir.join("share");
    let bin = dir.join("bin");
    fs::create_dir_all(data.join("applications")).unwrap();
    fs::create_dir_all(&bin).unwrap();
    // Built directly rather than through from_dirs: that adds the host's
    // Flatpak exports, and their apps would leak into these assertions.
    let env = Env {
        data_dirs: vec![data],
        path: vec![bin],
        flatpak_roots: vec![dir.join("home/.local/share/flatpak")],
        portable_roots: vec![
            dir.join("home/.config/portable/info"),
            dir.join("portable-info"),
        ],
        owner: None,
        config_home: dir.join("home/.config"),
        locale: None,
    };
    Fixture { dir, env }
}

fn app(fx: &Fixture, id: &str, body: &str) {
    let path = fx.env.data_dirs[0]
        .join("applications")
        .join(format!("{id}.desktop"));
    fs::write(path, body).unwrap();
}

fn binary(fx: &Fixture, name: &str) -> PathBuf {
    let path = fx.dir.join(name);
    fs::write(&path, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn executable_at(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "#!/bin/sh\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// `root` indexes `Env::portable_roots`: 0 is the account's config, 1 is
/// the system installation.
fn portable_config(fx: &Fixture, root: usize, id: &str, body: &str) {
    let dir = fx.env.portable_roots[root].join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config.toml"), body).unwrap();
}

fn portable_body(id: &str, target: &Path, overlay: bool) -> String {
    format!(
        "[metadata]\nappID = \"{id}\"\n[exec]\ntarget = \"{}\"\noverlay = {overlay}\n",
        target.display()
    )
}

/// A desktop entry that starts `portable` with `id`'s Portable config.
fn portable_app(fx: &Fixture, portable: &Path, id: &str) {
    app(
        fx,
        id,
        &format!(
            "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF={id} {}\n",
            portable.display()
        ),
    );
}

#[test]
fn absolute_and_path_commands() {
    let fx = fixture("basic");
    let abs = binary(&fx, "abs-bin");
    let rel = binary(&fx, "rel-bin");
    fs::rename(&rel, fx.env.path[0].join("rel-bin")).unwrap();
    app(
        &fx,
        "test.one",
        &format!(
            "[Desktop Entry]\nName=One\nExec={} %U\n[Desktop Action new]\nName=New\nExec={} --new\n",
            abs.display(),
            "rel-bin"
        ),
    );
    let resolved = resolve("test.one", &fx.env).unwrap();
    assert_eq!(resolved.name, "One");
    assert_eq!(resolved.paths.len(), 2);
    assert!(resolved.paths.contains(&fs::canonicalize(&abs).unwrap()));
    assert!(
        resolved
            .paths
            .contains(&fx.env.path[0].canonicalize().unwrap().join("rel-bin"))
    );
    assert!(resolved.notes.is_empty());
}

#[test]
fn path_lookup_skips_a_non_executable_file() {
    let mut fx = fixture("path-executable");
    let shadow = fx.env.path[0].join("editor");
    fs::write(&shadow, "").unwrap();
    fs::set_permissions(&shadow, fs::Permissions::from_mode(0o644)).unwrap();
    let editor = binary(&fx, "editor");
    fx.env.path.push(fx.dir.clone());
    app(&fx, "editor", "[Desktop Entry]\nExec=editor\n");
    assert_eq!(
        resolve("editor", &fx.env).unwrap().paths,
        vec![fs::canonicalize(editor).unwrap()]
    );
}

#[test]
fn quoted_first_word_and_escapes() {
    assert_eq!(
        split_exec(r#""/opt/my app/run" --flag "a b""#),
        vec!["/opt/my app/run", "--flag", "a b"]
    );
    // Field codes are not arguments, `%%` is a literal percent.
    assert_eq!(split_exec(r#"/usr/bin/x %F"#), vec!["/usr/bin/x"]);
    assert_eq!(
        split_exec(r#"/usr/bin/x 100%% %u"#),
        vec!["/usr/bin/x", "100%"]
    );
    // General escapes apply before quoting, so a path with a space has to
    // be quoted; unquoted, the decoded space separates two arguments.
    assert_eq!(split_exec(r#""/opt/my\sapp/run""#), vec!["/opt/my app/run"]);
    assert_eq!(
        split_exec(r#"/opt/my\sapp/run"#),
        vec!["/opt/my", "app/run"]
    );
    assert_eq!(split_exec(r#"/opt/a\\b"#), vec!["/opt/a\\b"]);
    // Inside quotes only the four escapes are special.
    assert_eq!(split_exec(r#"/x "a\"b" "c\d""#), vec!["/x", "a\"b", "c\\d"]);
}

#[test]
fn env_prefix_is_skipped() {
    let fx = fixture("env");
    let one = binary(&fx, "one-bin");
    let two = binary(&fx, "two-bin");
    app(
        &fx,
        "plain",
        &format!(
            "[Desktop Entry]\nName=X\nExec=env A=1 B=two {} --flag %u\n",
            one.display()
        ),
    );
    app(
        &fx,
        "options",
        &format!(
            "[Desktop Entry]\nName=X\nExec=/usr/bin/env -u OLD -i -- A=1 {}\n",
            two.display()
        ),
    );
    assert_eq!(
        resolve("plain", &fx.env).unwrap().paths,
        vec![fs::canonicalize(&one).unwrap()]
    );
    assert_eq!(
        resolve("options", &fx.env).unwrap().paths,
        vec![fs::canonicalize(&two).unwrap()]
    );
    // Not env: untouched. Only env: nothing left to resolve.
    assert_eq!(skip_env(&split_exec("environment A=1")).len(), 2);
    assert!(skip_env(&split_exec("env A=1")).is_empty());
}

#[test]
fn files_read_for_an_account_must_be_its_own() {
    let fx = fixture("owner");
    let home = fx.dir.join("share");
    let file = home.join("applications/mine.desktop");
    fs::write(&file, "[Desktop Entry]\nName=Mine\n").unwrap();
    // Root can read every file, so the positive case would pass even
    // without the ownership check. The Fedora and Debian package jobs run
    // as root inside their build containers, so give the file to a
    // non-root account there and exercise the same check. A rootless
    // container may not allow that chown, so skip only when it fails.
    let me = if unsafe { libc::geteuid() } == 0 {
        // Avoid 65534: that is the kernel's overflow uid, so a host file
        // owned by an unmapped uid could masquerade as this account.
        let account = 424_242;
        if let Err(error) = std::os::unix::fs::chown(&file, Some(account), Some(account)) {
            eprintln!(
                "skip files_read_for_an_account_must_be_its_own: cannot chown to uid {account}: {error}"
            );
            return;
        }
        account
    } else {
        unsafe { libc::getuid() }
    };
    let mut env = fx.env.clone();
    env.owner = Some((me, home.clone()));
    assert!(env.read(&file).unwrap().contains("Mine"));
    // A link to a file of someone else is refused, whatever its mode.
    let link = home.join("applications/link.desktop");
    std::os::unix::fs::symlink("/etc/passwd", &link).unwrap();
    assert_eq!(
        env.read(&link).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    // The same file under another account's name is refused too.
    env.owner = Some((me + 1, home.clone()));
    assert!(env.read(&file).is_err());
    // The account's own file stays readable outside its home, but a link
    // to another account's file is refused. Directories and FIFOs are
    // never read.
    env.owner = Some((me, fx.dir.join("elsewhere")));
    assert!(env.read(&file).is_ok());
    assert!(env.read(&link).is_err());
    assert!(env.read(&home).is_err());
    let fifo = home.join("applications/pipe.desktop");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
    assert!(env.read(&fifo).is_err());
}

#[test]
fn an_opened_file_is_trusted_by_its_own_path() {
    // A system file stays readable for any account.
    assert!(may_read_as_owner(
        1000,
        0,
        Some(Path::new("/usr/share/applications/x.desktop"))
    ));
    assert!(!may_read_as_owner(
        1000,
        1001,
        Some(Path::new("/opt/shared/x.desktop"))
    ));
    // Outside the system roots the opened object has to belong to the
    // account. A system directory holding a link elsewhere is judged by
    // where the descriptor actually leads.
    assert!(!may_read_as_owner(
        1000,
        1001,
        Some(Path::new("/home/other/x.desktop"))
    ));
    assert!(may_read_as_owner(
        1000,
        1000,
        Some(Path::new("/home/u/x.desktop"))
    ));
    // Without a resolved path, only the account's own file is safe.
    assert!(!may_read_as_owner(1000, 1001, None));
    assert!(may_read_as_owner(1000, 1000, None));
}

#[test]
fn system_roots_are_read_on_behalf_of_an_account() {
    assert!(system_path(Path::new("/usr/share/applications/x.desktop")));
    assert!(system_path(Path::new("/opt/app/x.desktop")));
    assert!(system_path(Path::new("/var/lib/flatpak/app/x.desktop")));
    assert!(!system_path(Path::new("/run/user/1000/x.desktop")));
    assert!(!system_path(Path::new("/home/u/.local/share/x.desktop")));
}

#[test]
fn the_manager_environment_comes_from_the_account_manager() {
    let uid = unsafe { libc::getuid() };
    let vars = session_env(uid);
    if vars.is_empty() {
        return;
    }
    assert!(vars.contains_key("XDG_RUNTIME_DIR") || vars.contains_key("PATH"));
}

#[test]
fn the_cgroup_manager_lookup_matches_the_process_scan() {
    let uid = unsafe { libc::getuid() };
    if let Some(vars) = session_env_cgroup(uid) {
        assert_eq!(Some(vars), session_env_proc(uid));
    }
}

#[test]
fn shells_and_own_programs_are_unsuitable() {
    assert!(unsuitable(Path::new("/usr/bin/bash")).is_some());
    assert!(unsuitable(Path::new("/usr/bin/python3.13")).is_some());
    assert!(unsuitable(Path::new("/usr/bin/pkttyagent")).is_some());
    // Other shells and runtimes would lock the session just the same.
    assert!(unsuitable(Path::new("/usr/bin/tcsh")).is_some());
    assert!(unsuitable(Path::new("/usr/bin/busybox")).is_some());
    assert!(unsuitable(Path::new("/usr/bin/lua")).is_some());
    // The shared Portable runtime would gate every sandbox.
    assert_eq!(program_class("portable"), Some(Unsuitable::SystemProgram));
    assert!(unsuitable(Path::new("/usr/bin/kwrite")).is_none());
    assert!(unsuitable(Path::new("/opt/firefox-nightly/firefox")).is_none());
}

#[test]
fn a_renamed_hard_link_to_a_shell_is_unsuitable() {
    let dir = std::env::temp_dir().join(format!("shisa-hard-link-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let link = dir.join("innocent-editor");
    if let Err(error) = fs::hard_link("/usr/bin/bash", &link) {
        // Protected hard links refuse a link to a system program the
        // account does not own, so some test systems cannot exercise the
        // inode path. Print a skip instead of failing a different check.
        eprintln!("skip hard link: {error}");
        let _ = fs::remove_dir_all(dir);
        return;
    }
    assert_eq!(unsuitable(&link), Some(Unsuitable::SystemProgram));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn an_opened_system_inode_is_checked_independently_of_its_path() {
    let metadata = fs::metadata("/usr/bin/bash").unwrap();
    assert_eq!(
        unsuitable_opened(Path::new("/unused/editor"), metadata.dev(), metadata.ino()),
        Some(Unsuitable::SystemProgram)
    );
}

#[test]
fn several_entries_of_one_app_share_the_path() {
    let fx = fixture("entries");
    let bin = binary(&fx, "editor");
    app(
        &fx,
        "editor",
        &format!("[Desktop Entry]\nName=X\nExec={} %F\n", bin.display()),
    );
    app(
        &fx,
        "editor-wayland",
        &format!(
            "[Desktop Entry]\nName=X\nExec={} --ozone-platform=wayland %F\n",
            bin.display()
        ),
    );
    for id in ["editor", "editor-wayland"] {
        let resolved = resolve(id, &fx.env).unwrap();
        assert_eq!(
            resolved.paths,
            vec![fs::canonicalize(&bin).unwrap()],
            "{id}"
        );
        assert!(resolved.notes.is_empty());
    }
    // A launcher told apart only by its environment is still shared.
    let launcher = binary(&fx, "launcher");
    for id in ["one", "two"] {
        app(
            &fx,
            id,
            &format!(
                "[Desktop Entry]\nName=X\nExec=env CONF={id} {} -- %u\n",
                launcher.display()
            ),
        );
    }
    assert!(resolve("one", &fx.env).unwrap().paths.is_empty());
}

#[test]
fn a_user_entry_shadows_the_system_copy_of_the_same_app() {
    let fx = fixture("shadow");
    let bin = binary(&fx, "tool-bin");
    let user = fx.dir.join("user");
    fs::create_dir_all(user.join("applications")).unwrap();
    // The user copy comes first in XDG_DATA_DIRS and is the one a launch
    // goes through. The system file of the same id must not turn this one
    // application into two that share the binary.
    fs::write(
        user.join("applications/tool.desktop"),
        format!("[Desktop Entry]\nName=Tool\nExec={} run\n", bin.display()),
    )
    .unwrap();
    app(
        &fx,
        "tool",
        &format!("[Desktop Entry]\nName=Tool\nExec={} app\n", bin.display()),
    );
    let mut env = fx.env.clone();
    env.data_dirs = vec![user, fx.env.data_dirs[0].clone()];
    let resolved = resolve("tool", &env).unwrap();
    assert_eq!(resolved.paths, vec![fs::canonicalize(&bin).unwrap()]);
    assert!(resolved.notes.is_empty());
}

#[test]
fn gio_url_handlers_share_the_packaged_apps_path() {
    let fx = fixture("gio-url-handlers");
    let bin = fx.env.path[0].join("Chat");
    executable_at(&bin);
    app(
        &fx,
        "org.example.Chat",
        "[Desktop Entry]\nType=Application\nName=Chat Client\nExec=env DESKTOPINTEGRATION=1 Chat -- %U\nMimeType=x-scheme-handler/chat;x-scheme-handler/room;\n[Desktop Action quit]\nExec=Chat -quit\n",
    );
    for id in ["userapp-Chat Client-ABC123", "userapp-Chat Client-DEF456"] {
        app(
            &fx,
            id,
            "[Desktop Entry]\nEncoding=UTF-8\nVersion=1.0\nType=Application\nNoDisplay=true\nExec=Chat -- %u\nName=Chat Client\n",
        );
    }
    let resolved = resolve("org.example.Chat", &fx.env).unwrap();
    assert_eq!(resolved.paths, vec![bin]);
    assert!(resolved.notes.is_empty());

    app(
        &fx,
        "org.example.Other",
        "[Desktop Entry]\nType=Application\nNoDisplay=true\nName=Other\nExec=env PROFILE=other Chat -- %u\n",
    );
    let resolved = resolve("org.example.Chat", &fx.env).unwrap();
    assert!(resolved.paths.is_empty());
    assert!(matches!(&resolved.notes[..], [Note::SharedRuntime(_)]));
}

#[test]
fn gio_url_handler_exemption_requires_matching_entries() {
    let fx = fixture("gio-url-handler-mismatch");
    executable_at(&fx.env.path[0].join("Chat"));
    fs::hard_link(fx.env.path[0].join("Chat"), fx.env.path[0].join("Other")).unwrap();
    let packaged = "[Desktop Entry]\nType=Application\nName=Chat Client\nExec=env DESKTOPINTEGRATION=1 Chat -- %U\nMimeType=x-scheme-handler/chat;\n";
    let handler =
        "[Desktop Entry]\nType=Application\nName=Chat Client\nNoDisplay=true\nExec=Chat -- %u\n";
    let handler_id = "userapp-Chat Client-ABC123";
    for (id, packaged, handler) in [
        (
            "org.example.Handler",
            packaged.to_owned(),
            handler.to_owned(),
        ),
        (
            "userapp-Chat Client-ABC12",
            packaged.to_owned(),
            handler.to_owned(),
        ),
        (
            "userapp-Chat Client-ABC12_",
            packaged.to_owned(),
            handler.to_owned(),
        ),
        (
            handler_id,
            packaged.to_owned(),
            handler.replace("Type=Application", "Type=Link"),
        ),
        (
            handler_id,
            packaged.to_owned(),
            handler.replace("true", "false"),
        ),
        (
            handler_id,
            packaged.to_owned(),
            handler.replace("Chat Client", "Other"),
        ),
        (
            handler_id,
            packaged.to_owned(),
            handler.replace("Chat --", "Chat --profile other --"),
        ),
        (handler_id, packaged.to_owned(), handler.replace("%u", "%f")),
        (
            handler_id,
            packaged.to_owned(),
            handler.replace("Chat --", "Other --"),
        ),
        (
            handler_id,
            packaged.to_owned(),
            format!("{handler}MimeType=x-scheme-handler/other;\n"),
        ),
        (
            handler_id,
            packaged.to_owned(),
            format!("{handler}[Desktop Action other]\nExec=Chat other\n"),
        ),
        (
            handler_id,
            packaged.replace("DESKTOPINTEGRATION=1", "PROFILE=chat"),
            handler.to_owned(),
        ),
        (
            handler_id,
            packaged.replace("x-scheme-handler/chat", "text/plain"),
            handler.to_owned(),
        ),
    ] {
        app(&fx, "org.example.Chat", &packaged);
        app(&fx, id, &handler);
        let resolved = resolve("org.example.Chat", &fx.env).unwrap();
        assert!(resolved.paths.is_empty(), "{id}\n{packaged}\n{handler}");
        assert!(matches!(&resolved.notes[..], [Note::SharedRuntime(_)]));
        fs::remove_file(fx.env.data_dirs[0].join(format!("applications/{id}.desktop"))).unwrap();
    }
}

#[test]
fn actions_of_one_app_do_not_make_its_binary_shared() {
    let fx = fixture("actions");
    let bin = binary(&fx, "multi-bin");
    app(
        &fx,
        "multi",
        &format!(
            "[Desktop Entry]\nName=Multi\nExec={} %U\n[Desktop Action open]\nName=Open\nExec={} open\n[Desktop Action new]\nName=New\nExec={} new-window\n",
            bin.display(),
            bin.display(),
            bin.display()
        ),
    );
    let resolved = resolve("multi", &fx.env).unwrap();
    assert_eq!(resolved.paths, vec![fs::canonicalize(&bin).unwrap()]);
    assert!(resolved.notes.is_empty());
}

#[test]
fn shared_runtime_is_not_marked() {
    let fx = fixture("shared");
    let electron = binary(&fx, "electron");
    for id in ["app.one", "app.two"] {
        app(
            &fx,
            id,
            &format!(
                "[Desktop Entry]\nName=X\nExec={} /opt/{id}/app.asar\n",
                electron.display()
            ),
        );
    }
    let resolved = resolve("app.one", &fx.env).unwrap();
    assert!(resolved.paths.is_empty());
    assert_eq!(
        resolved.notes,
        vec![Note::SharedRuntime(fs::canonicalize(&electron).unwrap())]
    );
    // A different binary in another app still resolves.
    let own = binary(&fx, "own-bin");
    app(
        &fx,
        "app.three",
        &format!("[Desktop Entry]\nName=X\nExec={}\n", own.display()),
    );
    assert_eq!(resolve("app.three", &fx.env).unwrap().paths.len(), 1);
}

#[test]
fn hard_links_to_a_shared_runtime_are_not_marked() {
    let fx = fixture("shared-hard-links");
    let runtime = binary(&fx, "runtime");
    let alias = runtime.with_file_name("runtime-alias");
    fs::hard_link(&runtime, &alias).unwrap();
    for (id, path) in [("app.one", &runtime), ("app.two", &alias)] {
        app(
            &fx,
            id,
            &format!(
                "[Desktop Entry]\nName=X\nExec={} /opt/{id}/app.asar\n",
                path.display()
            ),
        );
    }
    for (id, path) in [("app.one", runtime), ("app.two", alias)] {
        let resolved = resolve(id, &fx.env).unwrap();
        assert!(resolved.paths.is_empty());
        assert_eq!(
            resolved.notes,
            vec![Note::SharedRuntime(fs::canonicalize(path).unwrap())]
        );
    }
}

#[test]
fn a_portable_entry_marks_the_configured_target() {
    let fx = fixture("portable-absolute");
    let portable = binary(&fx, "portable");
    let target = binary(&fx, "example-target");
    portable_config(
        &fx,
        1,
        "com.example.app",
        &portable_body("com.example.app", &target, false),
    );
    app(
        &fx,
        "com.example.app",
        &format!(
            "[Desktop Entry]\nName=Example\nExec=env PORTABLE_CONF=com.example.app {} -- %u\n",
            portable.display()
        ),
    );
    let resolved = resolve("com.example.app", &fx.env).unwrap();
    assert_eq!(resolved.paths, vec![fs::canonicalize(&target).unwrap()]);
    assert!(resolved.notes.is_empty());
}

#[test]
fn a_renamed_portable_entry_reports_the_config_sandbox_id() {
    let fx = fixture("portable-renamed");
    let portable = binary(&fx, "portable");
    let target = binary(&fx, "renamed-target");
    portable_config(
        &fx,
        1,
        "renamed.entry",
        &portable_body("com.example.sandbox", &target, false),
    );
    app(
        &fx,
        "renamed.entry",
        &format!(
            "[Desktop Entry]\nName=Renamed\nExec=env PORTABLE_CONF=renamed.entry {}\n",
            portable.display()
        ),
    );
    assert_eq!(
        portable_sandbox_id("renamed.entry", &fx.env),
        Some("com.example.sandbox".into())
    );
    app(&fx, "plain", "[Desktop Entry]\nName=Plain\nExec=plain\n");
    assert_eq!(portable_sandbox_id("plain", &fx.env), None);
}

#[test]
fn an_absolute_portable_config_reports_its_sandbox_id() {
    let fx = fixture("portable-absolute-config");
    let portable = binary(&fx, "portable");
    let target = binary(&fx, "custom-target");
    let config = fx.dir.join("custom.toml");
    fs::write(&config, portable_body("com.example.custom", &target, false)).unwrap();
    app(
        &fx,
        "custom.entry",
        &format!(
            "[Desktop Entry]\nName=Custom\nExec=env PORTABLE_CONF={} {}\n",
            config.display(),
            portable.display()
        ),
    );
    assert_eq!(
        portable_sandbox_id("custom.entry", &fx.env),
        Some("com.example.custom".into())
    );
}

#[test]
fn a_portable_bare_target_prefers_the_app_bin_layer() {
    let fx = fixture("portable-overlay");
    let portable = binary(&fx, "portable");
    let overlay = fx.env.portable_roots[1].join("com.example.app/bin/run-app");
    executable_at(&overlay);
    // The same name in PATH must lose to the layer Portable puts on top.
    executable_at(&fx.env.path[0].join("run-app"));
    portable_config(
        &fx,
        1,
        "com.example.app",
        "[metadata]\nappID = \"com.example.app\"\n[exec]\ntarget = \"run-app\"\noverlay = true\n",
    );
    portable_app(&fx, &portable, "com.example.app");
    assert_eq!(
        resolve("com.example.app", &fx.env).unwrap().paths,
        vec![fs::canonicalize(&overlay).unwrap()]
    );
}

#[test]
fn a_portable_private_entry_shadows_path_even_without_an_exec_bit() {
    let fx = fixture("portable-shadowed");
    let portable = binary(&fx, "portable");
    let private = fx.env.portable_roots[1].join("com.example.app/bin/run-app");
    fs::create_dir_all(private.parent().unwrap()).unwrap();
    fs::write(&private, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o644)).unwrap();
    executable_at(&fx.env.path[0].join("run-app"));
    portable_config(
        &fx,
        1,
        "com.example.app",
        "[metadata]\nappID = \"com.example.app\"\n[exec]\ntarget = \"run-app\"\noverlay = true\n",
    );
    portable_app(&fx, &portable, "com.example.app");
    let resolved = resolve("com.example.app", &fx.env).unwrap();
    assert!(resolved.paths.is_empty());
    assert_eq!(
        resolved.notes,
        vec![Note::PortableEntryMissing("com.example.app".into())]
    );
}

#[test]
fn an_absolute_target_under_usr_bin_uses_the_portable_overlay() {
    let fx = fixture("portable-absolute-overlay");
    let portable = binary(&fx, "portable");
    let private = fx.env.portable_roots[1].join("com.example.app/bin/run-app");
    executable_at(&private);
    portable_config(
        &fx,
        1,
        "com.example.app",
        &portable_body("com.example.app", Path::new("/usr/bin/run-app"), true),
    );
    portable_app(&fx, &portable, "com.example.app");
    assert_eq!(
        resolve("com.example.app", &fx.env).unwrap().paths,
        vec![fs::canonicalize(&private).unwrap()]
    );
}

#[test]
fn a_portable_bare_target_without_overlay_uses_path() {
    let fx = fixture("portable-path");
    let portable = binary(&fx, "portable");
    let target = fx.env.path[0].join("run-app");
    executable_at(&target);
    portable_config(
        &fx,
        1,
        "com.example.app",
        "[metadata]\nappID = \"com.example.app\"\n[exec]\ntarget = \"run-app\"\noverlay = false\n",
    );
    portable_app(&fx, &portable, "com.example.app");
    assert_eq!(
        resolve("com.example.app", &fx.env).unwrap().paths,
        vec![fs::canonicalize(&target).unwrap()]
    );
}

#[test]
fn a_portable_app_id_cannot_leave_the_info_directory() {
    let fx = fixture("portable-traversal");
    let portable = binary(&fx, "portable");
    let outside = fx.dir.join("escape/bin/run-app");
    executable_at(&outside);
    portable_config(
        &fx,
        1,
        "com.example.app",
        "[metadata]\nappID = \"../escape\"\n[exec]\ntarget = \"run-app\"\noverlay = true\n",
    );
    portable_app(&fx, &portable, "com.example.app");
    let resolved = resolve("com.example.app", &fx.env).unwrap();
    assert!(resolved.paths.is_empty());
    assert_eq!(
        resolved.notes,
        vec![Note::PortableEntryMissing("com.example.app".into())]
    );
}

#[test]
fn a_portable_target_that_is_the_runtime_is_not_marked() {
    let fx = fixture("portable-runtime");
    let portable = binary(&fx, "portable");
    portable_config(
        &fx,
        1,
        "com.example.app",
        &portable_body("com.example.app", &portable, false),
    );
    portable_app(&fx, &portable, "com.example.app");
    let resolved = resolve("com.example.app", &fx.env).unwrap();
    assert!(resolved.paths.is_empty());
    assert_eq!(
        resolved.notes,
        vec![Note::PortableEntryMissing("com.example.app".into())]
    );
}

#[test]
fn a_portable_user_config_shadows_the_system_config() {
    let fx = fixture("portable-shadow");
    let portable = binary(&fx, "portable");
    let user_target = binary(&fx, "user-target");
    let system_target = binary(&fx, "system-target");
    portable_config(
        &fx,
        0,
        "com.example.app",
        &portable_body("com.example.app", &user_target, false),
    );
    portable_config(
        &fx,
        1,
        "com.example.app",
        &portable_body("com.example.app", &system_target, false),
    );
    portable_app(&fx, &portable, "com.example.app");
    assert_eq!(
        resolve("com.example.app", &fx.env).unwrap().paths,
        vec![fs::canonicalize(&user_target).unwrap()]
    );
}

#[test]
fn a_broken_portable_user_config_does_not_fall_back_to_system() {
    let fx = fixture("portable-broken");
    let portable = binary(&fx, "portable");
    let system_target = binary(&fx, "system-target");
    portable_config(&fx, 0, "com.example.app", "[metadata\nappID =");
    portable_config(
        &fx,
        1,
        "com.example.app",
        &portable_body("com.example.app", &system_target, false),
    );
    portable_app(&fx, &portable, "com.example.app");
    let resolved = resolve("com.example.app", &fx.env).unwrap();
    assert!(resolved.paths.is_empty());
    assert_eq!(
        resolved.notes,
        vec![Note::PortableEntryMissing("com.example.app".into())]
    );
}

#[test]
fn a_missing_portable_target_is_a_note() {
    let fx = fixture("portable-missing");
    let portable = binary(&fx, "portable");
    portable_app(&fx, &portable, "com.example.app");
    let resolved = resolve("com.example.app", &fx.env).unwrap();
    assert!(resolved.paths.is_empty());
    assert_eq!(
        resolved.notes,
        vec![Note::PortableEntryMissing("com.example.app".into())]
    );
}

#[test]
fn portable_entries_do_not_share_the_runtime_binary() {
    let fx = fixture("portable-shared");
    let portable = binary(&fx, "portable");
    for id in ["app.one", "app.two"] {
        let target = binary(&fx, &format!("{id}-target"));
        portable_config(&fx, 1, id, &portable_body(id, &target, false));
        portable_app(&fx, &portable, id);
    }
    for id in ["app.one", "app.two"] {
        let resolved = resolve(id, &fx.env).unwrap();
        assert_eq!(resolved.paths.len(), 1, "{id}");
        assert!(
            !resolved
                .notes
                .iter()
                .any(|note| matches!(note, Note::SharedRuntime(_))),
            "{id}: {:?}",
            resolved.notes
        );
    }
}

#[test]
fn desktop_stamps_notice_directory_changes() {
    let fx = fixture("stamp");
    let stamp = DesktopStamp::capture(&fx.env);
    assert!(stamp.matches());
    app(
        &fx,
        "one",
        "[Desktop Entry]\nType=Application\nName=One\nExec=one\n",
    );
    assert!(!stamp.matches());
    let stamp = DesktopStamp::capture(&fx.env);
    let nested = fx.env.data_dirs[0].join("applications/sub");
    fs::create_dir_all(&nested).unwrap();
    assert!(!stamp.matches());
    let stamp = DesktopStamp::capture(&fx.env);
    assert!(stamp.matches());
    fs::write(nested.join("two.desktop"), "[Desktop Entry]\n").unwrap();
    assert!(!stamp.matches());
}

#[test]
fn cached_file_facts_follow_metadata_changes() {
    let fx = fixture("facts-cache");
    let wanted = vec!["one".to_string()];
    let mut cache = FileFactsCache::default();
    app(
        &fx,
        "one",
        "[Desktop Entry]\nName=One\nExec=one\nStartupWMClass=first\n",
    );
    assert_eq!(
        cache.window_aliases(&wanted, &fx.env),
        vec![("first".into(), "one".into())]
    );
    app(
        &fx,
        "one",
        "[Desktop Entry]\nName=One\nExec=one\nStartupWMClass=second\n",
    );
    assert_eq!(
        cache.window_aliases(&wanted, &fx.env),
        vec![("second".into(), "one".into())]
    );
    app(
        &fx,
        "two",
        "[Desktop Entry]\nName=Two\nExec=two\nStartupWMClass=second\n",
    );
    assert!(cache.window_aliases(&wanted, &fx.env).is_empty());
}

#[test]
fn display_names_resolve_several_ids() {
    let fx = fixture("display-names");
    app(
        &fx,
        "one",
        "[Desktop Entry]\nType=Application\nName=One\nExec=one\n",
    );
    app(
        &fx,
        "two",
        "[Desktop Entry]\nType=Application\nName=Two\\sApp\nExec=two\n",
    );
    app(
        &fx,
        "hidden",
        "[Desktop Entry]\nType=Application\nHidden=true\nName=Hidden\nExec=hidden\n",
    );
    let ids = vec![
        "one".to_string(),
        "missing".to_string(),
        "hidden".to_string(),
        "two".to_string(),
    ];
    assert_eq!(
        display_names(&ids, &fx.env),
        vec!["One", "missing", "hidden", "Two App"]
    );
}

#[test]
fn window_aliases_follow_startup_wm_class() {
    let fx = fixture("aliases");
    app(
        &fx,
        "com.tencent.wechat",
        "[Desktop Entry]\nName=WeChat\nExec=wechat\nStartupWMClass=wechat\n",
    );
    assert_eq!(
        window_aliases(&["com.tencent.wechat".into()], &fx.env),
        vec![("wechat".into(), "com.tencent.wechat".into())]
    );
    // The same class on two apps is ambiguous and must not attribute a
    // window to either one.
    app(
        &fx,
        "com.example.other",
        "[Desktop Entry]\nName=Other\nExec=other\nStartupWMClass=wechat\n",
    );
    assert!(
        window_aliases(
            &["com.tencent.wechat".into(), "com.example.other".into()],
            &fx.env
        )
        .is_empty()
    );
    // An unprotected app's claim is ambiguous too, so hiding the
    // protected app must not take over that class.
    assert!(window_aliases(&["com.tencent.wechat".into()], &fx.env).is_empty());
}

#[test]
fn a_class_equal_to_another_apps_id_is_not_an_alias() {
    let fx = fixture("alias-other-id");
    app(
        &fx,
        "com.example.one",
        "[Desktop Entry]\nName=One\nExec=one\nStartupWMClass=com.example.two\n",
    );
    app(
        &fx,
        "com.example.two",
        "[Desktop Entry]\nName=Two\nExec=two\n",
    );
    // App two's windows report its own id as the class. Mapping that id
    // to app one would conceal them under app one's lock.
    assert!(window_aliases(&["com.example.one".into()], &fx.env).is_empty());
}

#[test]
fn a_startup_wm_class_equal_to_the_id_is_not_an_alias() {
    let fx = fixture("alias-self");
    app(
        &fx,
        "org.kde.kate",
        "[Desktop Entry]\nName=Kate\nExec=kate\nStartupWMClass=org.kde.kate\n",
    );
    assert!(window_aliases(&["org.kde.kate".into()], &fx.env).is_empty());
}

#[test]
fn duplicate_inode_is_listed_once() {
    let fx = fixture("dedup");
    let bin = binary(&fx, "dup-bin");
    app(
        &fx,
        "dup.one",
        &format!(
            "[Desktop Entry]\nName=A\nExec={}\nExec={}\n",
            bin.display(),
            bin.display()
        ),
    );
    assert_eq!(resolve("dup.one", &fx.env).unwrap().paths.len(), 1);
}

#[test]
fn subdirectory_ids() {
    let fx = fixture("subdir");
    let bin = binary(&fx, "k-bin");
    let dir = fx.env.data_dirs[0].join("applications/kde4");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("kapp.desktop"),
        format!("[Desktop Entry]\nName=K\nExec={}\n", bin.display()),
    )
    .unwrap();
    assert_eq!(resolve("kde4-kapp", &fx.env).unwrap().name, "K");
}

#[test]
fn symlinked_directories_are_not_walked() {
    let fx = fixture("symlink-dir");
    let bin = binary(&fx, "linked-bin");
    let outside = fx.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("hidden.desktop"),
        format!("[Desktop Entry]\nName=Hidden\nExec={}\n", bin.display()),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, fx.env.data_dirs[0].join("applications/linkdir")).unwrap();
    // The subdirectory id would be linkdir-hidden if the link were
    // followed. A user-controlled symlink must not steer the root scan.
    assert!(matches!(
        resolve("linkdir-hidden", &fx.env),
        Err(Error::NotFound)
    ));
    // A symlinked desktop file itself is still read.
    let file = outside.join("linked.desktop");
    fs::write(
        &file,
        format!("[Desktop Entry]\nName=Linked\nExec={}\n", bin.display()),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        &file,
        fx.env.data_dirs[0].join("applications/visible.desktop"),
    )
    .unwrap();
    let installed = installed(&fx.env);
    assert!(
        installed
            .iter()
            .any(|a| a.id == "visible" && a.name == "Linked"),
        "{installed:?}"
    );
    assert!(!installed.iter().any(|a| a.id == "linkdir-hidden"));
}

#[test]
fn the_scan_budget_counts_directory_entries_not_desktop_files() {
    let fx = fixture("scan-budget");
    let dir = fx.dir.join("many");
    fs::create_dir_all(&dir).unwrap();
    for i in 0..10 {
        fs::write(dir.join(format!("file-{i}")), "").unwrap();
    }
    let mut out = Vec::new();
    let mut visited = 0;
    let complete = walk_desktop_files(&dir, "", &mut out, 0, &mut visited, 4);
    assert!(!complete);
    assert_eq!(visited, 4);
    assert!(out.is_empty());

    // The production budget reaches the desktop file, an empty one does
    // not. The visited count above is what keeps a tree of unrelated files
    // from being walked without bound.
    let bin = binary(&fx, "budget-bin");
    app(
        &fx,
        "budget.test",
        &format!("[Desktop Entry]\nName=Budget\nExec={}\n", bin.display()),
    );
    let (empty, complete) = all_desktop_files_with(&fx.env, 0);
    assert!(empty.is_empty());
    assert!(!complete);
    let (files, complete) = all_desktop_files_with(&fx.env, MAX_ENTRIES);
    assert!(complete);
    assert!(files.iter().any(|(id, _)| id == "budget.test"));
}

#[test]
fn one_data_directory_cannot_consume_the_whole_scan_budget() {
    let fx = fixture("scan-share");
    let first = fx.env.data_dirs[0].join("applications");
    for i in 0..10 {
        fs::write(first.join(format!("junk-{i}")), "").unwrap();
    }
    let second = fx.dir.join("second-share");
    fs::create_dir_all(second.join("applications")).unwrap();
    let bin = binary(&fx, "share-bin");
    fs::write(
        second.join("applications/share.test.desktop"),
        format!("[Desktop Entry]\nName=Share\nExec={}\n", bin.display()),
    )
    .unwrap();
    let mut env = fx.env.clone();
    env.data_dirs.push(second);
    let (files, complete) = all_desktop_files_with(&env, 4);
    assert!(
        files.iter().any(|(id, _)| id == "share.test"),
        "a directory full of unrelated files used the whole scan budget"
    );
    assert!(
        !complete,
        "a truncated directory must mark the scan incomplete"
    );
}

#[test]
fn a_missing_applications_directory_is_complete() {
    let fx = fixture("missing-applications");
    let missing = fx.dir.join("not-installed");
    let mut out = Vec::new();
    let mut visited = 0;
    assert!(
        walk_desktop_files(&missing, "", &mut out, 0, &mut visited, 16),
        "a missing applications directory must count as empty, not truncated"
    );
    assert!(out.is_empty());
}

#[test]
fn a_subtree_beyond_the_scan_depth_marks_the_scan_incomplete() {
    let fx = fixture("scan-depth");
    let apps = fx.env.data_dirs[0].join("applications");
    let deep = apps.join("d0/d1/d2/d3");
    fs::create_dir_all(&deep).unwrap();
    fs::write(
        deep.join("deep.desktop"),
        "[Desktop Entry]\nName=Deep\nExec=deep\n",
    )
    .unwrap();
    fs::write(
        apps.join("d0/d1/d2/visible.desktop"),
        "[Desktop Entry]\nName=Visible\nExec=visible\n",
    )
    .unwrap();
    let (files, complete) = all_desktop_files_with(&fx.env, MAX_ENTRIES);
    assert!(!complete, "a skipped subtree must mark the scan incomplete");
    assert!(files.iter().any(|(id, _)| id == "d0-d1-d2-visible"));
    assert!(!files.iter().any(|(id, _)| id.contains("deep")));
}

/// The real deployment layout: `current -> <arch>/<branch>` and
/// `<arch>/<branch>/active -> <commit>`. The resolver keeps the
/// `current/active` path so a reload follows the links.
fn flatpak_deployment(fx: &Fixture, id: &str, command: &str) -> PathBuf {
    let app = fx.dir.join("home/.local/share/flatpak/app").join(id);
    let branch = app.join("x86_64/stable");
    let commit = branch.join("commit");
    fs::create_dir_all(commit.join("files/bin")).unwrap();
    fs::write(
        commit.join("metadata"),
        format!("[Application]\nname={id}\ncommand={command}\n"),
    )
    .unwrap();
    symlink("commit", branch.join("active")).unwrap();
    symlink("x86_64/stable", app.join("current")).unwrap();
    let base = app.join("current/active");
    executable_at(&base.join(format!("files/bin/{command}")));
    base
}

#[test]
fn flatpak_deployment_entry() {
    let fx = fixture("flatpak");
    let base = flatpak_deployment(&fx, "org.example.App", "example");
    // Name `flatpak` through the fixture PATH: an absolute /usr/bin path
    // would make the test depend on the host's Flatpak installation.
    binary(&fx, "flatpak");
    fs::rename(fx.dir.join("flatpak"), fx.env.path[0].join("flatpak")).unwrap();
    let mut env = fx.env.clone();
    env.flatpak_roots = vec![fx.dir.join("home/.local/share/flatpak")];
    app(
        &fx,
        "org.example.App",
        "[Desktop Entry]\nName=Example\nExec=flatpak run --branch=stable --arch=x86_64 org.example.App\n",
    );
    let resolved = resolve("org.example.App", &env).unwrap();
    // The path keeps `current/active`, so it survives an update.
    assert_eq!(resolved.paths, vec![base.join("files/bin/example")]);
    assert!(resolved.notes.is_empty());
    // Global options before `run` still name the deployment entry.
    app(
        &fx,
        "org.example.App",
        "[Desktop Entry]\nName=Example\nExec=flatpak --user run --branch=stable org.example.App\n",
    );
    assert_eq!(
        resolve("org.example.App", &env).unwrap().paths,
        vec![base.join("files/bin/example")]
    );
    // The generated `--command=/app/bin/<name>` form names the same file.
    app(
        &fx,
        "org.example.App",
        "[Desktop Entry]\nName=Example\nExec=flatpak run --branch=stable --arch=x86_64 --command=/app/bin/example org.example.App\n",
    );
    let resolved = resolve("org.example.App", &env).unwrap();
    assert_eq!(resolved.paths, vec![base.join("files/bin/example")]);
    assert!(resolved.notes.is_empty());
    // A bare command is looked up in the deployment's bin.
    app(
        &fx,
        "org.example.App",
        "[Desktop Entry]\nName=Example\nExec=flatpak run --command=example org.example.App\n",
    );
    assert_eq!(
        resolve("org.example.App", &env).unwrap().paths,
        vec![base.join("files/bin/example")]
    );
    // A metadata command that leaves the deployment is refused.
    fs::write(
        base.join("metadata"),
        "[Application]\ncommand=/usr/bin/sh\n",
    )
    .unwrap();
    assert!(resolve("org.example.App", &env).unwrap().paths.is_empty());
}

#[test]
fn flatpak_user_deployments_follow_the_xdg_data_home() {
    let fx = fixture("flatpak-xdg-data-home");
    let id = "org.example.App";
    flatpak_deployment(&fx, id, "example");
    let data_home = fx.dir.join("custom-data");
    fs::create_dir(&data_home).unwrap();
    fs::rename(
        fx.dir.join("home/.local/share/flatpak"),
        data_home.join("flatpak"),
    )
    .unwrap();
    binary(&fx, "flatpak");
    fs::rename(fx.dir.join("flatpak"), fx.env.path[0].join("flatpak")).unwrap();
    let exports = data_home.join("flatpak/exports/share/applications");
    fs::create_dir_all(&exports).unwrap();
    fs::write(
        exports.join(format!("{id}.desktop")),
        format!("[Desktop Entry]\nName=Example\nExec=flatpak run --user {id}\n"),
    )
    .unwrap();
    let env = Env::from_dirs(
        data_home.clone(),
        "",
        fx.env.path[0].to_str().unwrap(),
        fx.env.config_home.clone(),
    );
    let resolved = resolve(id, &env).unwrap();
    assert_eq!(
        resolved.paths,
        vec![data_home.join(format!("flatpak/app/{id}/current/active/files/bin/example"))]
    );
    assert!(resolved.notes.is_empty());
}

#[test]
fn flatpak_nondefault_selection_is_flagged() {
    let fx = fixture("flatpak-nondefault");
    let base = flatpak_deployment(&fx, "org.example.App", "example");
    binary(&fx, "flatpak");
    fs::rename(fx.dir.join("flatpak"), fx.env.path[0].join("flatpak")).unwrap();
    let mut env = fx.env.clone();
    env.flatpak_roots = vec![fx.dir.join("home/.local/share/flatpak")];
    let note = Note::FlatpakEntryUnconfirmed("org.example.App".into());
    for exec in [
        "flatpak run --branch=beta org.example.App",
        "flatpak run --arch=aarch64 org.example.App",
        "flatpak run --command=/app/bin/other org.example.App",
        "flatpak run --installation=test org.example.App",
        "flatpak run --app-path=/tmp/deploy org.example.App",
    ] {
        app(
            &fx,
            "org.example.App",
            &format!("[Desktop Entry]\nName=Example\nExec={exec}\n"),
        );
        let resolved = resolve("org.example.App", &env).unwrap();
        // The default entry stays so the app can be protected and its
        // paths edited. The note says the launch may use another binary.
        assert_eq!(
            resolved.paths,
            vec![base.join("files/bin/example")],
            "{exec}"
        );
        assert_eq!(resolved.notes, vec![note.clone()], "{exec}");
    }
}

#[test]
fn flatpak_system_selection_skips_the_user_root() {
    let fx = fixture("flatpak-system");
    flatpak_deployment(&fx, "org.example.App", "example");
    binary(&fx, "flatpak");
    fs::rename(fx.dir.join("flatpak"), fx.env.path[0].join("flatpak")).unwrap();
    let mut env = fx.env.clone();
    env.flatpak_roots = vec![fx.dir.join("home/.local/share/flatpak")];
    app(
        &fx,
        "org.example.App",
        "[Desktop Entry]\nName=Example\nExec=flatpak --system run org.example.App\n",
    );
    let resolved = resolve("org.example.App", &env).unwrap();
    assert!(resolved.paths.is_empty());
    assert_eq!(
        resolved.notes,
        vec![Note::FlatpakEntryMissing("org.example.App".into())]
    );
}

#[test]
fn flatpak_id_skips_option_values() {
    let args = |s: &str| split_exec(s);
    assert_eq!(
        flatpak_id(&args(
            "/usr/bin/flatpak run --branch 1.0 --arch x86_64 org.example.App"
        )),
        Some("org.example.App".into())
    );
    assert_eq!(
        flatpak_id(&args("/usr/bin/flatpak run org.example.App")),
        Some("org.example.App".into())
    );
    // Global options before the subcommand are skipped too.
    assert_eq!(
        flatpak_id(&args("/usr/bin/flatpak --user run org.example.App")),
        Some("org.example.App".into())
    );
    assert_eq!(
        flatpak_id(&args(
            "/usr/bin/flatpak --installation test --arch x86_64 run --branch stable org.example.App"
        )),
        Some("org.example.App".into())
    );
    assert_eq!(
        flatpak_id(&args("/usr/bin/flatpak -- run org.example.App")),
        Some("org.example.App".into())
    );
    // Not a run invocation: there is no application id to find.
    assert_eq!(
        flatpak_id(&args("/usr/bin/flatpak --user install org.example.App")),
        None
    );
    // Not a reverse-DNS id with three elements, and nothing that can walk
    // a path.
    assert_eq!(flatpak_id(&args("/usr/bin/flatpak run ../etc")), None);
    assert_eq!(flatpak_id(&args("/usr/bin/flatpak run a.b")), None);
}

#[test]
fn lists_installed_apps() {
    let fx = fixture("installed");
    let bin = binary(&fx, "i-bin");
    app(
        &fx,
        "list.two",
        &format!(
            "[Desktop Entry]\nType=Application\nName=Two\nIcon=two\nExec={}\n",
            bin.display()
        ),
    );
    app(
        &fx,
        "list.one",
        &format!(
            "[Desktop Entry]\nType=Application\nName=One\nExec={}\n",
            bin.display()
        ),
    );
    app(
        &fx,
        "list.link",
        "[Desktop Entry]\nType=Link\nName=Site\nURL=https://example.org\n",
    );
    app(
        &fx,
        "list.hidden",
        &format!(
            "[Desktop Entry]\nType=Application\nNoDisplay=true\nName=Hidden\nExec={}\n",
            bin.display()
        ),
    );
    // Hidden=true removes the entry, unlike NoDisplay, which only keeps it
    // out of menus.
    app(
        &fx,
        "list.gone",
        &format!(
            "[Desktop Entry]\nType=Application\nHidden=true\nName=Gone\nExec={}\n",
            bin.display()
        ),
    );
    let ids: Vec<_> = installed(&fx.env)
        .into_iter()
        .map(|a| (a.id, a.name, a.icon))
        .collect();
    assert_eq!(
        ids,
        vec![
            ("list.one".to_string(), "One".to_string(), String::new()),
            ("list.two".to_string(), "Two".to_string(), "two".to_string()),
        ]
    );
    assert!(matches!(
        resolve("list.gone", &fx.env),
        Err(Error::NotFound)
    ));
}

#[test]
fn display_name_falls_back_to_the_id() {
    let fx = fixture("display-name");
    let bin = binary(&fx, "n-bin");
    app(
        &fx,
        "name.one",
        &format!(
            "[Desktop Entry]\nType=Application\nName=One\\sApp\nExec={}\n",
            bin.display()
        ),
    );
    assert_eq!(display_name("name.one", &fx.env), "One App");
    assert_eq!(display_name("name.none", &fx.env), "name.none");
    app(
        &fx,
        "name.hidden",
        &format!(
            "[Desktop Entry]\nType=Application\nHidden=true\nName=H\nExec={}\n",
            bin.display()
        ),
    );
    assert_eq!(display_name("name.hidden", &fx.env), "name.hidden");
}

#[test]
fn own_user_environment_has_usr_share() {
    let uid = unsafe { libc::getuid() };
    let env = Env::for_user(uid).unwrap();
    let home = crate::users::home(uid).unwrap();
    assert!(
        env.data_dirs
            .iter()
            .any(|d| d == &home.join(".local/share"))
    );
    assert!(env.data_dirs.iter().any(|d| d == Path::new("/usr/share")));
}

#[test]
fn localized_names() {
    let fx = fixture("locale");
    let bin = binary(&fx, "l-bin");
    app(
        &fx,
        "loc.one",
        &format!(
            "[Desktop Entry]\nType=Application\nName=Default\nName[zh_CN]=中文\nName[zh]=简中\nExec={}\n",
            bin.display()
        ),
    );
    let mut env = fx.env.clone();
    env.locale = Some("zh_CN.UTF-8".into());
    assert_eq!(display_name("loc.one", &env), "中文");
    env.locale = Some("zh_TW.UTF-8".into());
    assert_eq!(display_name("loc.one", &env), "简中");
    env.locale = Some("de_DE.UTF-8".into());
    assert_eq!(display_name("loc.one", &env), "Default");
    env.locale = None;
    assert_eq!(display_name("loc.one", &env), "Default");
}

#[test]
fn missing_app_and_missing_command() {
    let fx = fixture("missing");
    assert!(matches!(resolve("nope", &fx.env), Err(Error::NotFound)));
    app(
        &fx,
        "bad.one",
        "[Desktop Entry]\nName=B\nExec=does-not-exist --x\n",
    );
    let resolved = resolve("bad.one", &fx.env).unwrap();
    assert!(resolved.paths.is_empty());
    assert_eq!(
        resolved.notes,
        vec![Note::CommandNotFound("does-not-exist".into())]
    );
}

#[test]
fn ignored_groups_and_comments() {
    let fx = fixture("groups");
    let bin = binary(&fx, "grp-bin");
    app(
        &fx,
        "grp.one",
        &format!(
            "# comment\n[Desktop Entry]\nName=N\nNoDisplay=true\n[Extra]\nExec={}\n",
            bin.display()
        ),
    );
    assert!(resolve("grp.one", &fx.env).unwrap().paths.is_empty());
}

mod properties {
    use super::*;
    use proptest::prelude::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn property_fixture() -> Fixture {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fixture(&format!("prop-{}", NEXT.fetch_add(1, Ordering::Relaxed)))
    }

    fn desktop_entry(class: Option<&str>) -> String {
        let class = class.map_or_else(String::new, |class| format!("StartupWMClass={class}\n"));
        format!("[Desktop Entry]\nName=App\nExec=app\n{class}")
    }

    proptest! {
        /// A window class must map to exactly one app, that app must be
        /// one the caller asked about, and no class may be another
        /// installed app's id. A partial scan must publish nothing.
        #[test]
        fn every_alias_names_one_unambiguous_claimant(
            entries in prop::collection::btree_map(
                0usize..6,
                prop::option::of((0usize..6, any::<bool>())),
                0..6,
            ),
            wanted in prop::collection::vec(0usize..6, 0..=6),
        ) {
            let fx = property_fixture();
            let ids: Vec<String> = entries.keys().map(|index| format!("app{index}")).collect();
            let mut claims: std::collections::HashMap<String, Vec<String>> =
                std::collections::HashMap::new();
            for (index, class) in &entries {
                let id = format!("app{index}");
                let class = class.map(|(number, is_app_id)| {
                    if is_app_id {
                        format!("app{number}")
                    } else {
                        format!("class{number}")
                    }
                });
                app(&fx, &id, &desktop_entry(class.as_deref()));
                if let Some(class) = class
                    && class != id
                {
                    claims.entry(class).or_default().push(id);
                }
            }
            let wanted: Vec<String> = wanted
                .iter()
                .filter(|index| entries.contains_key(*index))
                .map(|index| format!("app{index}"))
                .collect();
            let mut expected: Vec<(String, String)> = claims
                .into_iter()
                .filter(|(class, claimants)| {
                    claimants.len() == 1
                        && !ids.contains(class)
                        && wanted.contains(&claimants[0])
                })
                .map(|(class, claimants)| (class, claimants[0].clone()))
                .collect();
            expected.sort();
            prop_assert_eq!(window_aliases_with(&wanted, &fx.env, MAX_ENTRIES), expected);
        }
    }

    /// The alias cache is only safe because a partial table is discarded.
    /// A scan that read the alias but exhausted the budget before
    /// finishing must discard the partial table.
    #[test]
    fn a_partial_scan_publishes_no_aliases() {
        let fx = property_fixture();
        app(
            &fx,
            "app0",
            "[Desktop Entry]\nName=App\nExec=app\nStartupWMClass=app0-class\n",
        );
        let second = fx.dir.join("second-share");
        std::fs::create_dir_all(second.join("applications")).unwrap();
        for name in ["junk-1", "junk-2"] {
            std::fs::write(second.join("applications").join(name), "").unwrap();
        }
        let mut env = fx.env.clone();
        env.data_dirs.push(second);
        let wanted = vec!["app0".to_string()];
        assert_eq!(
            window_aliases_with(&wanted, &fx.env, MAX_ENTRIES),
            vec![("app0-class".into(), "app0".into())]
        );
        // The first directory produced the alias, then the second one
        // exhausted the two-entry budget. Without the completeness guard
        // this partial table would publish that alias.
        assert!(
            window_aliases_with(&wanted, &env, 2).is_empty(),
            "a scan that read the alias but stopped early must not publish it"
        );
    }
}
