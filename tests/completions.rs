use std::process::Command;

#[test]
fn generates_supported_adapters_only() {
    for shell in ["bash", "zsh", "fish", "powershell", "cmd"] {
        let result = Command::new(env!("CARGO_BIN_EXE_eirene"))
            .args(["completions", shell])
            .output()
            .unwrap();
        assert_eq!(result.status.success(), shell != "cmd");
        assert_eq!(
            String::from_utf8(result.stdout)
                .unwrap()
                .contains("__complete"),
            shell != "cmd"
        );
    }
}

#[cfg(unix)]
#[test]
fn bash_completes_commands_flags_and_local_values() {
    let binary = std::path::Path::new(env!("CARGO_BIN_EXE_eirene"));
    let status = Command::new("bash")
        .args([
            "--noprofile",
            "--norc",
            "-ec",
            r#"
        PATH="$1:$PATH"
        export EIRENE_HOME=$(mktemp -d)
        trap 'rm -rf "$EIRENE_HOME"' EXIT
        cd "$EIRENE_HOME"
        mkdir sessions
        touch sessions/9581c355-a44e-4d5a-bf81-48c05c530e23.jsonl
        echo '{"connection":{"providers":{"test":{"model":"demo-model"}}}}' >config.json
        echo '{"mcpServers":{"alpha":{},"bad;command":{}}}' >.mcp.json
        # macOS Bash 3.2 can read an empty script when sourcing /dev/fd.
        eirene completions bash > eirene.bash
        source ./eirene.bash
        check() {
            local expected=$1
            shift
            COMP_WORDS=(eirene "$@")
            COMP_CWORD=$#
            _eirene_complete
            [[ "${COMPREPLY[*]}" == "$expected" ]]
        }
        check mcp mc
        check --resume --resu
        check 9581c355 --resume ''
        check 9581c355 --resume 958
        touch sessions/example.jsonl
        check workspace-write --sandbox wo
        check example sessions show ex
        check demo-model --model demo
        check alpha mcp get ''
        check '' mcp add -- foo
    "#,
            "bash",
        ])
        .arg(binary.parent().unwrap())
        .status()
        .unwrap();
    assert!(status.success());
}
