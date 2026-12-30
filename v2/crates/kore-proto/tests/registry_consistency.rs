use std::collections::{BTreeMap, BTreeSet};

use kore_proto::object_model::{METHODS, TERMINAL_METHODS};
use kore_proto::registry::{
    api_operation, api_operations, cli_command, cli_commands, group_label, group_order, ApiSurface,
    CliGroup, RiskLevel, CONTRACT_SCHEMA_VERSION,
};

const EXPECTED_CLI_COMMANDS: &[&str] = &[
    "daemon",
    "relay",
    "session",
    "window",
    "block",
    "client",
    "actions",
    "do",
    "new",
    "ls",
    "view",
    "run",
    "attach",
    "send",
    "send-key",
    "capture",
    "wake",
    "shell",
    "kill",
    "split",
    "focus",
    "zoom",
    "move",
    "swap",
    "resize",
    "layout",
    "cp",
    "forward",
    "open",
    "events",
    "wait",
    "workspace",
    "mcp",
    "api",
    "pair",
    "server",
    "config",
    "keymap",
    "login-server",
    "completion",
    "terminfo",
    "hosts",
    "whoami",
    "skill",
    "hooks",
    "version",
    "help",
    "acp",
    "guide",
    "schema",
];

const ALL_GROUPS: &[CliGroup] = &[
    CliGroup::Workbench,
    CliGroup::Layout,
    CliGroup::TerminalIo,
    CliGroup::FilesTransfers,
    CliGroup::AutomationAgents,
    CliGroup::ServerMesh,
    CliGroup::ConfigDiagnostics,
];

#[test]
fn schema_version_is_one() {
    assert_eq!(CONTRACT_SCHEMA_VERSION, 1);
}

#[test]
fn api_operations_match_object_model_exactly() {
    let ops = api_operations();
    assert_eq!(ops.len(), METHODS.len() + TERMINAL_METHODS.len());
    assert_eq!(METHODS.len(), 78, "control method count");
    assert_eq!(ops.len(), 104);

    let names: BTreeSet<&str> = ops.iter().map(|op| op.name).collect();
    assert_eq!(names.len(), ops.len(), "API operation names must be unique");

    let expected: BTreeSet<&str> = METHODS
        .iter()
        .map(|spec| spec.name)
        .chain(TERMINAL_METHODS.iter().copied())
        .collect();
    assert_eq!(
        names, expected,
        "API operations must cover METHODS + TERMINAL_METHODS exactly"
    );

    for op in &ops {
        assert!(
            !op.summary.trim().is_empty(),
            "empty summary for {}",
            op.name
        );
        assert_ne!(
            op.summary, op.name,
            "uncurated fallback summary for {}",
            op.name
        );
        assert!(
            !op.summary.contains('\n'),
            "summary must be one line for {}",
            op.name
        );
    }

    for spec in METHODS {
        let op = ops
            .iter()
            .find(|op| op.name == spec.name)
            .expect("control op present");
        assert_eq!(
            op.surface,
            ApiSurface::Control,
            "{} must be a control op",
            spec.name
        );
    }
    for name in TERMINAL_METHODS {
        let op = ops
            .iter()
            .find(|op| op.name == *name)
            .expect("terminal op present");
        assert_eq!(
            op.surface,
            ApiSurface::Terminal,
            "{name} must be a terminal op"
        );
    }

    for level in [RiskLevel::R0, RiskLevel::R1, RiskLevel::R2, RiskLevel::R3] {
        assert!(
            ops.iter().any(|op| op.risk == level),
            "risk level {level:?} must be used"
        );
    }

    // Single-operation lookup agrees with the full list, and unknown names return None.
    for op in &ops {
        assert_eq!(api_operation(op.name).as_ref(), Some(op));
    }
    assert!(api_operation("session.no_such_method").is_none());
    assert!(api_operation("no_such_terminal_method").is_none());
}

#[test]
fn api_operation_risk_classification_is_sensible() {
    let get = |name: &str| api_operation(name).unwrap_or_else(|| panic!("missing {name}"));

    let list = get("session.list");
    assert_eq!(list.risk, RiskLevel::R0);
    assert!(list.idempotent);

    let create = get("session.create");
    assert_eq!(create.risk, RiskLevel::R1);
    assert!(create.idempotent);

    let label = get("session.set_label");
    assert_eq!(label.risk, RiskLevel::R2);
    assert!(label.idempotent);

    let batch = get("batch.apply");
    assert_eq!(batch.surface, ApiSurface::Control);
    assert_eq!(batch.risk, RiskLevel::R2);
    assert!(batch.idempotent);

    for destructive in [
        "session.destroy",
        "session.close_window",
        "block.close",
        "server.stop",
    ] {
        assert_eq!(
            get(destructive).risk,
            RiskLevel::R3,
            "{destructive} should be R3"
        );
    }

    let format = get("format");
    assert_eq!(format.surface, ApiSurface::Terminal);
    assert_eq!(format.risk, RiskLevel::R0);
    assert!(format.idempotent);

    let write = get("write");
    assert_eq!(write.surface, ApiSurface::Terminal);
    assert_eq!(write.risk, RiskLevel::R2);
    assert!(!write.idempotent);

    let rename = get("rename");
    assert!(rename.idempotent);
}

#[test]
fn cli_commands_cover_visible_top_level_commands() {
    let commands = cli_commands();
    assert_eq!(commands.len(), 50);
    assert_eq!(commands.len(), EXPECTED_CLI_COMMANDS.len());

    let names: BTreeSet<&str> = commands.iter().map(|cmd| cmd.name).collect();
    let expected: BTreeSet<&str> = EXPECTED_CLI_COMMANDS.iter().copied().collect();
    assert_eq!(names, expected);
    assert_eq!(
        names.len(),
        commands.len(),
        "CLI command names must be unique"
    );
    assert!(names.contains("guide"));
    assert!(names.contains("schema"));
    assert!(
        !names.contains("__internal"),
        "hidden commands must stay out of the registry"
    );
}

#[test]
fn cli_command_aliases_and_examples_are_valid() {
    let commands = cli_commands();

    // Command names and aliases share one namespace.
    let mut namespace: BTreeMap<&str, &str> = BTreeMap::new();
    for cmd in commands {
        assert!(
            namespace.insert(cmd.name, cmd.name).is_none(),
            "duplicate CLI name {}",
            cmd.name
        );
        for alias in cmd.aliases {
            assert!(!alias.is_empty(), "empty alias on {}", cmd.name);
            assert!(
                namespace.insert(alias, cmd.name).is_none(),
                "alias {alias} on {} collides with an existing command or alias",
                cmd.name
            );
        }
    }

    let expected_aliases: &[(&str, &[&str])] = &[
        ("window", &["tab"]),
        ("block", &["panel", "pane"]),
        ("ls", &["list"]),
        ("forward", &["fwd"]),
    ];
    for cmd in commands {
        let expected = expected_aliases
            .iter()
            .find(|(name, _)| *name == cmd.name)
            .map(|(_, aliases)| *aliases)
            .unwrap_or(&[]);
        assert_eq!(cmd.aliases, expected, "unexpected aliases for {}", cmd.name);
    }

    for cmd in commands {
        assert!(
            !cmd.summary.trim().is_empty(),
            "empty summary for {}",
            cmd.name
        );
        assert!(
            !cmd.summary.contains('\n'),
            "summary must be one line for {}",
            cmd.name
        );
        assert!(
            !cmd.examples.is_empty(),
            "{} needs at least one example",
            cmd.name
        );
        for example in cmd.examples {
            assert!(
                example.starts_with("kore "),
                "example {example:?} for {} must start with \"kore \"",
                cmd.name
            );
        }
    }
}

#[test]
fn cli_lookup_and_groups_are_consistent() {
    let commands = cli_commands();

    for cmd in commands {
        let found = cli_command(cmd.name).unwrap_or_else(|| panic!("missing {}", cmd.name));
        assert_eq!(found, cmd);
    }
    assert!(cli_command("__internal").is_none());
    assert!(cli_command("not-a-command").is_none());
    assert!(
        cli_command("tab").is_none(),
        "aliases are not canonical command names"
    );

    let order = group_order();
    assert_eq!(order.len(), ALL_GROUPS.len());
    let ordered: BTreeSet<CliGroup> = order.iter().copied().collect();
    let all: BTreeSet<CliGroup> = ALL_GROUPS.iter().copied().collect();
    assert_eq!(
        ordered, all,
        "group_order must cover every group exactly once"
    );
    assert_eq!(
        order,
        &[
            CliGroup::Workbench,
            CliGroup::Layout,
            CliGroup::TerminalIo,
            CliGroup::FilesTransfers,
            CliGroup::AutomationAgents,
            CliGroup::ServerMesh,
            CliGroup::ConfigDiagnostics,
        ]
    );

    let mut labels = BTreeSet::new();
    for group in order {
        assert!(
            commands.iter().any(|cmd| cmd.group == *group),
            "group {group:?} must contain at least one command"
        );
        let label = group_label(*group);
        assert!(!label.trim().is_empty());
        assert!(labels.insert(label), "duplicate group label {label:?}");
    }
    for cmd in commands {
        assert!(
            order.contains(&cmd.group),
            "{} has an unlisted group",
            cmd.name
        );
    }
}

#[test]
fn registry_serializes_to_json() {
    let ops = api_operations();
    let ops_json = serde_json::to_value(&ops).expect("api_operations must serialize");
    let arr = ops_json
        .as_array()
        .expect("api_operations must be a JSON array");
    assert_eq!(arr.len(), ops.len());
    for (op, value) in ops.iter().zip(arr) {
        assert_eq!(value["name"], op.name);
        assert_eq!(value["summary"], op.summary);
        assert_eq!(value["idempotent"], op.idempotent);
        assert_eq!(
            value["surface"],
            match op.surface {
                ApiSurface::Control => "control",
                ApiSurface::Terminal => "terminal",
            }
        );
        assert_eq!(
            value["risk"],
            match op.risk {
                RiskLevel::R0 => "r0",
                RiskLevel::R1 => "r1",
                RiskLevel::R2 => "r2",
                RiskLevel::R3 => "r3",
            }
        );
    }

    let commands = cli_commands();
    let cmds_json = serde_json::to_value(commands).expect("cli_commands must serialize");
    let arr = cmds_json
        .as_array()
        .expect("cli_commands must be a JSON array");
    assert_eq!(arr.len(), commands.len());
    for (cmd, value) in commands.iter().zip(arr) {
        assert_eq!(value["name"], cmd.name);
        assert_eq!(value["summary"], cmd.summary);
        assert_eq!(value["aliases"], serde_json::json!(cmd.aliases));
        assert_eq!(value["examples"], serde_json::json!(cmd.examples));
        assert!(value["group"].as_str().is_some_and(|g| !g.is_empty()));
    }

    assert!(serde_json::to_string(&ops).is_ok());
    assert!(serde_json::to_string(commands).is_ok());
}
