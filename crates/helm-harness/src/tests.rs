//! Registry parsing, caching and the catalog.

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;

use crate::catalog::{Catalog, HarnessPrefs, parse_overrides};
use crate::env::Environment;
use crate::harness::{Availability, HarnessSource, LaunchKind};
use crate::install::current_platform;
use crate::registry::{FetchOutcome, RegistryCache, parse};

const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn sample() -> String {
    let platform = current_platform().unwrap_or("linux-x86_64");
    format!(
        r#"{{
  "version": "1.0.0",
  "agents": [
    {{
      "id": "zeta-agent", "name": "Zeta", "version": "2.0.0",
      "description": "Runs with uvx.",
      "distribution": {{ "uvx": {{ "package": "zeta-acp==2.0.0", "args": ["-x"], "env": {{ "ZETA_MODEL": "fast" }} }} }}
    }},
    {{
      "id": "alpha", "name": "Alpha", "version": "1.2.3",
      "description": "Binary and npx.", "website": "https://alpha.example",
      "distribution": {{
        "binary": {{
          "{platform}": {{ "archive": "https://alpha.example/alpha.tar.gz", "cmd": "./alpha", "args": ["acp"], "sha256": "{SHA}" }},
          "plan9-mips": {{ "archive": "https://alpha.example/alpha-plan9.tar.gz", "cmd": "./alpha", "sha256": "{SHA}" }},
          "unsafe-os": {{ "archive": "http://alpha.example/alpha.tar.gz", "cmd": "./alpha", "sha256": "{SHA}" }}
        }},
        "npx": {{ "package": "alpha-acp@1.2.3", "args": ["--acp"] }}
      }}
    }},
    {{
      "id": "unverified", "name": "Unverified", "version": "0.1.0",
      "distribution": {{ "binary": {{ "{platform}": {{ "archive": "https://x.example/u.zip", "cmd": "./u" }} }} }}
    }},
    {{ "id": "broken", "name": 7 }},
    {{
      "id": "codex-acp", "name": "Codex", "version": "9.9.9",
      "distribution": {{ "npx": {{ "package": "@agentclientprotocol/codex-acp@9.9.9" }} }}
    }}
  ]
}}"#
    )
}

#[test]
fn parses_registry_agents_and_drops_unverifiable_binaries() {
    let entries = parse(&sample()).unwrap();
    let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
    // Sorted by name; the broken agent is gone.
    assert_eq!(ids, vec!["alpha", "codex-acp", "unverified", "zeta-agent"]);
    let unverified = entries
        .iter()
        .find(|entry| entry.id == "unverified")
        .unwrap();
    assert!(unverified.unverified && unverified.launches.is_empty());
    assert!(!entries[0].unverified);

    let alpha = &entries[0];
    assert_eq!(alpha.kinds(), vec!["binary", "npx"]);
    let LaunchKind::Download { version, targets } = &alpha.launches[0] else {
        panic!("a download first");
    };
    assert_eq!(version, "1.2.3");
    assert_eq!(targets.len(), 2, "the http archive is refused");
    assert!(alpha.runs_here() || current_platform().is_none());
    assert_eq!(alpha.website.as_deref(), Some("https://alpha.example"));

    let zeta = entries
        .iter()
        .find(|entry| entry.id == "zeta-agent")
        .unwrap();
    assert_eq!(zeta.env, vec![("ZETA_MODEL".into(), "fast".into())]);
    let harness = zeta.harness();
    assert_eq!(
        harness.source,
        HarnessSource::Registry {
            version: "2.0.0".into()
        }
    );
    assert!(parse("not json").is_err());
}

#[test]
fn uvx_agents_need_uv_and_binaries_install_on_first_use() {
    let entries = parse(&sample()).unwrap();
    let mut env = Environment::default();
    env.set("PATH", "");
    let zeta = entries
        .iter()
        .find(|entry| entry.id == "zeta-agent")
        .unwrap()
        .harness();
    assert!(matches!(
        zeta.availability(&env),
        Availability::Missing { what, .. } if what.contains("uvx")
    ));
    if current_platform().is_some() {
        let root = tempfile::tempdir().unwrap();
        env.harness_dir = Some(root.path().to_path_buf());
        let alpha = entries[0].harness();
        // No Node.js, but Helm can download the binary.
        assert_eq!(
            alpha.availability(&env),
            Availability::Installable {
                version: "1.2.3".into()
            }
        );
        assert_eq!(alpha.download_version(), Some("1.2.3"));
        assert!(alpha.installed_versions(&env).is_empty());
        std::fs::create_dir_all(root.path().join("alpha/1.0.0")).unwrap();
        assert_eq!(alpha.installed_versions(&env), vec!["1.0.0".to_string()]);
    }
}

#[test]
fn builtins_take_registry_pins_but_keep_local_installs_first() {
    let catalog = Catalog::new(parse(&sample()).unwrap(), &[]);
    let codex = catalog.get("codex-acp").unwrap();
    assert_eq!(codex.name, "Codex");
    assert!(codex.login_hint.is_some(), "Helm's sign-in hint stays");
    assert!(
        matches!(&codex.launches[0], LaunchKind::Program { program, .. } if program == "codex-acp")
    );
    assert!(matches!(
        &codex.launches[1],
        LaunchKind::Npx { package, .. } if package == "@agentclientprotocol/codex-acp@<=9.9.9"
    ));
    assert_eq!(
        codex.source,
        HarnessSource::Registry {
            version: "9.9.9".into()
        }
    );
    // Built-ins without a registry entry keep their own launches.
    let gemini = catalog.get("gemini").unwrap();
    assert_eq!(gemini.source, HarnessSource::BuiltIn);

    // An entry Helm can't verify doesn't replace a built-in's launches.
    let unverified = sample().replace("\"id\": \"unverified\"", "\"id\": \"cursor\"");
    let catalog = Catalog::new(parse(&unverified).unwrap(), &[]);
    let cursor = catalog.get("cursor").unwrap();
    assert_eq!(cursor.source, HarnessSource::BuiltIn);
    assert!(
        matches!(&cursor.launches[..], [LaunchKind::Program { program, .. }] if program == "cursor-agent")
    );
}

#[test]
fn pickers_list_built_ins_and_added_agents() {
    let catalog = Catalog::new(parse(&sample()).unwrap(), &[]);
    let ids = |prefs: &HarnessPrefs| -> Vec<String> {
        catalog
            .listed(prefs)
            .into_iter()
            .map(|harness| harness.id)
            .collect()
    };
    let none = HarnessPrefs::default();
    assert!(ids(&none).contains(&"claude-acp".to_string()));
    assert!(
        !ids(&none).contains(&"alpha".to_string()),
        "registry agents are opt-in"
    );
    assert!(catalog.get("alpha").is_some(), "but still known by id");

    let prefs = HarnessPrefs {
        added: vec!["alpha".into(), "no-such-agent".into()],
        hidden: vec!["kiro".into()],
        default: None,
        keys: Vec::new(),
    };
    let listed = ids(&prefs);
    assert_eq!(listed.last().map(String::as_str), Some("alpha"));
    assert!(!listed.contains(&"kiro".to_string()));
    assert!(!listed.contains(&"no-such-agent".to_string()));
}

#[test]
fn harnesses_json_adds_replaces_and_adjusts() {
    let overrides = parse_overrides(
        r#"[
          { "id": "mine", "name": "Mine", "command": "/opt/mine/bin/agent", "args": ["--acp"] },
          { "id": "codex-acp", "env": { "OPENAI_API_KEY": "sk-test" } },
          { "id": "fake", "login": ["fake-login", "--now"], "api_key_env": "FAKE_KEY" },
          { "id": "goose", "command": "goose-nightly", "args": ["acp"] },
          { "id": "kiro", "disabled": true }
        ]"#,
    )
    .unwrap();
    let catalog = Catalog::new(Vec::new(), &overrides);
    let mine = catalog.get("mine").unwrap();
    assert_eq!(mine.source, HarnessSource::Custom);
    assert!(matches!(&mine.launches[0], LaunchKind::Path { args, .. } if args == &["--acp"]));

    let codex = catalog.get("codex-acp").unwrap();
    assert_eq!(codex.env, vec![("OPENAI_API_KEY".into(), "sk-test".into())]);
    assert_eq!(
        codex.launches.len(),
        2,
        "env-only overrides keep the launches"
    );

    // Login commands and key variables can be set without replacing launches.
    let claude = catalog.get("claude-acp").unwrap();
    assert_eq!(
        claude.login_command.as_deref(),
        Some(&["claude".to_string()][..])
    );
    assert_eq!(claude.api_key_env.as_deref(), Some("ANTHROPIC_API_KEY"));
    let mine = parse_overrides(
        r#"[{ "id": "x", "command": "x", "login": ["x", "login"], "api_key_env": "X_KEY" }]"#,
    )
    .unwrap();
    let custom = Catalog::new(Vec::new(), &mine);
    let x = custom.get("x").unwrap();
    assert_eq!(
        x.login_command,
        Some(vec!["x".to_string(), "login".to_string()])
    );
    assert_eq!(x.api_key_env.as_deref(), Some("X_KEY"));

    let goose = catalog.get("goose").unwrap();
    assert!(
        matches!(&goose.launches[..], [LaunchKind::Program { program, .. }] if program == "goose-nightly")
    );

    let listed: Vec<String> = catalog
        .listed(&HarnessPrefs::default())
        .into_iter()
        .map(|harness| harness.id)
        .collect();
    assert!(listed.contains(&"mine".to_string()));
    assert!(!listed.contains(&"kiro".to_string()));

    assert!(parse_overrides(r#"[{ "name": "no id" }]"#).is_err());
    assert!(parse_overrides(r#"[{ "id": "x", "comand": "typo" }]"#).is_err());
}

#[test]
fn agent_env_reaches_the_launch() {
    let entries = parse(&sample()).unwrap();
    let mut harness = entries
        .iter()
        .find(|entry| entry.id == "zeta-agent")
        .unwrap()
        .harness();
    harness.launches = vec![LaunchKind::Path {
        program: std::env::current_exe().unwrap(),
        args: Vec::new(),
    }];
    let mut env = Environment::default();
    env.set("ZETA_MODEL", "slow");
    let launch = harness.launch(&env, std::path::Path::new("/tmp")).unwrap();
    assert!(launch.env.contains(&("ZETA_MODEL".into(), "fast".into())));
    assert_eq!(
        launch
            .env
            .iter()
            .filter(|(key, _)| key == "ZETA_MODEL")
            .count(),
        1
    );
}

/// Serves `responses` in order on a local port, recording each request.
fn serve(responses: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/registry.json", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            requests.push(request);
            stream.write_all(response.as_bytes()).unwrap();
        }
        requests
    });
    (url, handle)
}

#[test]
fn refreshes_the_cache_with_the_etag() {
    let body = sample();
    let ok = format!(
        "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let unchanged = "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n".to_string();
    let (url, server) = serve(vec![ok, unchanged]);
    let data = tempfile::tempdir().unwrap();
    let cache = RegistryCache::new(data.path());
    assert!(cache.load().is_none());

    let FetchOutcome::Updated(entries) = cache.fetch_from(&url).unwrap() else {
        panic!("the first fetch downloads");
    };
    assert_eq!(entries.len(), 4);
    let cached = cache.load().unwrap();
    assert_eq!(cached.entries, entries);
    assert!(cached.checked_at.is_some());

    assert!(matches!(
        cache.fetch_from(&url).unwrap(),
        FetchOutcome::Unchanged
    ));
    let requests = server.join().unwrap();
    assert!(!requests[0].to_ascii_lowercase().contains("if-none-match"));
    assert!(
        requests[1]
            .to_ascii_lowercase()
            .contains("if-none-match: \"v1\"")
    );
}

/// `HELM_TEST_REGISTRY=<path to a downloaded registry.json>` checks the
/// parser against the live registry.
#[test]
fn parses_a_real_registry_when_given() {
    let Ok(path) = std::env::var("HELM_TEST_REGISTRY") else {
        return;
    };
    let json = std::fs::read_to_string(path).unwrap();
    let entries = parse(&json).unwrap();
    for entry in &entries {
        println!("{:<24} {:<10} {:?}", entry.id, entry.version, entry.kinds());
    }
    println!("{} agents", entries.len());
    assert!(entries.len() > 20);
    let catalog = Catalog::new(entries, &[]);
    for id in [
        "claude-acp",
        "codex-acp",
        "gemini",
        "opencode",
        "goose",
        "cursor",
        "kiro",
    ] {
        let harness = catalog.get(id).unwrap();
        println!(
            "{id}: {:?}",
            harness
                .launches
                .iter()
                .map(|l| match l {
                    LaunchKind::Program { program, .. } => format!("program {program}"),
                    LaunchKind::Npx { package, .. } => format!("npx {package}"),
                    LaunchKind::Uvx { package, .. } => format!("uvx {package}"),
                    LaunchKind::Path { .. } => "path".into(),
                    LaunchKind::Download { version, .. } => format!("download {version}"),
                })
                .collect::<Vec<_>>()
        );
    }
}

#[cfg(unix)]
#[test]
fn harnesses_json_is_private_to_its_owner() {
    use std::os::unix::fs::PermissionsExt as _;

    use crate::catalog::prepare_overrides_file;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/harnesses.json");
    prepare_overrides_file(&path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert!(
        parse_overrides(&std::fs::read_to_string(&path).unwrap()).is_ok(),
        "the template parses"
    );

    // An existing file keeps its contents and loses others' access.
    std::fs::write(&path, "[]").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    prepare_overrides_file(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[]");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
