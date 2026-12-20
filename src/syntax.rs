use std::path::Path;
use std::sync::LazyLock;
use syntect::parsing::syntax_definition::{Context, MatchOperation, MatchPattern, Pattern};
use syntect::parsing::{SyntaxDefinition, SyntaxReference, SyntaxSet};

pub static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(build_syntax_set);

pub fn for_label(label: &str) -> Option<&'static SyntaxReference> {
    let path = Path::new(label);
    let filename = path.file_name()?.to_str()?;
    let token = filename.trim_start_matches('.');
    // A bare fence label can be an extension, while paths can have no extension.
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or(if label == filename { token } else { "" })
        .to_ascii_lowercase();
    let extension = extension.as_str();
    if is_config(path, filename, extension)
        && !matches!(extension, "dockerfile" | "containerfile" | "toml")
    {
        return SYNTAX.find_syntax_by_name("Configuration");
    }
    grammar(path, filename, extension).or_else(|| SYNTAX.find_syntax_by_token(token))
}

pub fn is_config(path: &Path, filename: &str, extension: &str) -> bool {
    let filename = filename.to_ascii_lowercase();
    matches!(
        extension,
        "conf"
            | "cfg"
            | "cnf"
            | "ini"
            | "toml"
            | "env"
            | "properties"
            | "desktop"
            | "service"
            | "socket"
            | "timer"
            | "target"
            | "mount"
            | "automount"
            | "path"
            | "slice"
            | "scope"
            | "swap"
            | "network"
            | "netdev"
            | "link"
            | "rules"
            | "list"
            | "sources"
            | "sysctl"
            | "repo"
            | "htaccess"
            | "htpasswd"
            | "htgroups"
            | "apacheconf"
            | "nginx"
            | "device"
            | "nspawn"
            | "dnssd"
            | "preset"
            | "hwdb"
            | "sysusers"
            | "container"
            | "volume"
            | "kube"
            | "quadlet"
            | "flatpakref"
            | "flatpakrepo"
            | "hook"
            | "pacnew"
            | "pacsave"
            | "rpmnew"
            | "rpmsave"
            | "ovpn"
            | "nmconnection"
            | "netrc"
            | "kconfig"
            | "ghostty"
            | "inf"
            | "reg"
            | "url"
            | "theme"
            | "prefs"
            | "gitconfig"
            | "gitattributes"
            | "gitignore"
            | "editorconfig"
            | "mime"
            | "types"
            | "zone"
            | "nft"
            | "sysconfig"
            | "rasi"
            | "xresources"
            | "kcfgc"
            | "iptables"
            | "ip6tables"
    ) || matches!(
        filename.as_str(),
        ".htaccess"
            | ".htpasswd"
            | ".htgroups"
            | "htaccess"
            | "htpasswd"
            | "htgroups"
            | "fastcgi_params"
            | "scgi_params"
            | "uwsgi_params"
            | "proxy_params"
            | "caddyfile"
            | "locale.gen"
            | "locale.alias"
            | "debian_version"
            | "arch-release"
            | "ld.so.preload"
            | "fstab.bak"
            | "fstab.old"
            | "main.cf"
            | "master.cf"
            | "resolv.conf.head"
            | "resolv.conf.tail"
            | "tmux.conf.local"
            | ".tmux.conf.local"
            | ".gtkrc-2.0"
            | "kdeglobals"
            | "kwinrc"
            | "konsolerc"
            | "dolphinrc"
            | "kglobalshortcutsrc"
            | "dunstrc"
            | "sxhkdrc"
            | "mtab"
            | "anacrontab"
            | "inittab"
            | "shells"
            | "modules"
            | "issue"
            | "hosts.allow"
            | "hosts.deny"
            | "hosts.equiv"
            | "networks"
            | "aliases"
            | "ethers"
            | "login.defs"
            | "subuid"
            | "subgid"
            | "adjtime"
            | "mirrorlist"
            | "printcap"
            | "authorized_keys"
            | "authorized_keys2"
            | "known_hosts"
            | "known_hosts.old"
            | "ssh_known_hosts"
            | "sshd_config.default"
            | "moduli"
            | "inputrc"
            | ".inputrc"
            | ".npmrc"
            | ".yarnrc"
            | ".curlrc"
            | ".wgetrc"
            | ".netrc"
            | ".hgrc"
            | ".pylintrc"
            | ".coveragerc"
            | ".flake8"
            | ".gitignore"
            | ".gitattributes"
            | ".ignore"
            | ".rgignore"
            | ".fdignore"
            | ".dockerignore"
            | ".npmignore"
            | ".containerignore"
            | ".gcloudignore"
            | ".eslintignore"
            | ".prettierignore"
            | ".xresources"
            | ".xdefaults"
            | ".dircolors"
            | "dir_colors"
            | "user-dirs.dirs"
            | "fstab"
            | "crypttab"
            | "hosts"
            | "hostname"
            | "nsswitch"
            | "resolvconf"
            | "passwd"
            | "group"
            | "shadow"
            | "gshadow"
            | "services"
            | "protocols"
            | "sudoers"
            | "crontab"
            | "environment"
            | "os-release"
            | "lsb-release"
            | "ssh_config"
            | "sshd_config"
            | "config"
            | "interfaces"
            | "exports"
            | ".gitconfig"
            | ".gitmodules"
            | ".editorconfig"
            | ".env"
            | "dockerfile"
            | "containerfile"
    ) || filename.starts_with(".env.")
        || filename.starts_with("dockerfile.")
        || filename.starts_with("containerfile.")
        || path.parent().is_some_and(|parent| {
            if matches!(
                extension,
                "sh" | "bash"
                    | "py"
                    | "pl"
                    | "js"
                    | "lua"
                    | "rb"
                    | "j2"
                    | "jinja"
                    | "jinja2"
                    | "erb"
                    | "yaml"
                    | "yml"
                    | "json"
            ) {
                return false;
            }
            // Only match direct children. Nested directories can contain scripts and templates.
            matches!(
                parent.file_name().and_then(|s| s.to_str()),
                Some(
                    "pam.d"
                        | "sudoers.d"
                        | "cron.d"
                        | "sites-available"
                        | "sites-enabled"
                        | "mods-enabled"
                        | "mods-available"
                        | "logrotate.d"
                        | "apt.conf.d"
                        | "preferences.d"
                        | "interfaces.d"
                        | "sshd_config.d"
                        | "ssh_config.d"
                        | "sysctl.d"
                        | "modules-load.d"
                        | "modprobe.d"
                        | "tmpfiles.d"
                        | "sysusers.d"
                        | "environment.d"
                        | "limits.d"
                        | "rsyslog.d"
                )
            ) || (matches!(
                filename.as_str(),
                "access" | "transport" | "virtual" | "aliases"
            ) && parent.ends_with("postfix"))
                || (extension.is_empty()
                    && ["etc/default", "etc/sysconfig", "etc/nginx/snippets"]
                        .iter()
                        .any(|dir| parent.ends_with(dir)))
                || (filename == "credentials" && parent.ends_with(".aws"))
        })
}

pub fn grammar(path: &Path, filename: &str, extension: &str) -> Option<&'static SyntaxReference> {
    if extension.is_empty()
        && path
            .parent()
            .is_some_and(|p| p.ends_with("etc/init.d") || p.ends_with("etc/profile.d"))
    {
        return SYNTAX.find_syntax_by_extension("sh");
    }
    SYNTAX
        .find_syntax_by_extension(filename)
        .or_else(|| SYNTAX.find_syntax_by_extension(extension))
        .or_else(|| {
            let fallback = match (filename.to_ascii_lowercase().as_str(), extension) {
                (
                    ".bashrc" | ".bash_profile" | ".bash_login" | ".profile" | ".zshrc" | ".zshenv"
                    | ".zprofile" | ".zlogin" | "bashrc" | "profile" | "zshrc" | "zshenv"
                    | "pkgbuild",
                    _,
                ) => "sh",
                ("gnumakefile" | "makefile", _) => "Makefile",
                ("gemfile" | "rakefile" | "vagrantfile" | "podfile" | "brewfile", _) => "rb",
                ("build" | "workspace", _) => "py",
                ("cmakelists.txt", _) => "cmake",
                (
                    "pipfile.lock" | ".babelrc" | ".swcrc" | ".jshintrc" | ".bowerrc" | ".nycrc"
                    | ".watchmanconfig" | ".firebaserc",
                    _,
                ) => "json",
                (
                    ".clang-format" | ".clang-tidy" | ".eslintrc" | ".prettierrc" | ".yamllint"
                    | "fish_history" | "citation.cff" | ".clangd",
                    _,
                ) => "yaml",
                (
                    "cargo.lock" | "poetry.lock" | "uv.lock" | "pipfile" | "pdm.lock"
                    | "gopkg.lock",
                    _,
                ) => "toml",
                (
                    ".xinitrc" | ".xsession" | ".xprofile" | ".xsessionrc" | ".kshrc"
                    | ".bash_logout" | "bash.bashrc" | "rc.local" | "envvars" | "apkbuild",
                    _,
                ) => "sh",
                ("justfile" | ".envrc" | ".bash_aliases" | ".zlogout", _) => "sh",
                (file, _)
                    if file.starts_with("dockerfile.") || file.starts_with("containerfile.") =>
                {
                    "dockerfile"
                }
                (_, extension) => match extension {
                    "ebuild" | "eclass" | "kshrc" | "bashrc" | "zshrc" | "zprofile" | "zshenv"
                    | "zlogin" | "zlogout" | "bash_profile" | "bash_logout" | "command" => "sh",
                    "ron" => "rs",
                    "tml" => "toml",
                    "es6" | "pac" | "es" | "jsm" | "njs" => "js",
                    "j2" | "jinja" | "jinja2" | "twig" | "hbs" | "handlebars" | "mustache"
                    | "ejs" | "liquid" | "heex" | "eex" | "razor" | "cshtml" => "html",
                    "jsonld" | "jsonlines" | "ndgeojson" | "topojson" | "tfstate"
                    | "code-workspace" | "code-snippets" | "mcmeta" | "gltf" | "avsc" => "json",
                    "vsixmanifest" | "vbproj" | "vcxproj" | "slnx" | "axml" | "axaml" | "resx"
                    | "rng" | "wsdl" | "xsd" | "xul" | "xib" | "storyboard" | "qrc" | "kml"
                    | "gpx" | "rdf" | "atom" | "pom" | "nuspec" | "manifest" => "xml",
                    "bazel" | "vpy" | "xsh" | "xonshrc" | "wsgi" | "pyde" | "sage" | "pyxdep" => {
                        "py"
                    }
                    "mkd" | "mkdn" | "mdwn" | "mdtxt" | "rmd" | "mdoc" => "md",
                    "nse" | "rockspec" => "lua",
                    "tpp" | "tcc" | "ipp" | "ixx" | "cppm" | "cxxm" | "inl" | "metal" | "geom"
                    | "tesc" | "tese" | "comp" | "fx" | "fxh" => "cpp",
                    "psql" | "hql" | "cql" | "prc" | "pks" | "pkb" => "sql",
                    "ts" | "tsx" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => "js",
                    "typescript" | "javascriptreact" | "typescriptreact" | "babel" | "node"
                    | "nodejs" => "js",
                    "vue" | "svelte" | "astro" | "htmx" | "xhtml" => "html",
                    "jsonc" | "json5" | "jsonl" | "ndjson" | "geojson" | "ipynb"
                    | "webmanifest" | "har" => "json",
                    "svg" | "xaml" | "xsl" | "xslt" | "csproj" | "fsproj" | "props" | "targets"
                    | "plist" | "ps1xml" | "xmlschema" | "ui" => "xml",
                    "pyi" | "pyw" | "pyx" | "pxd" | "bzl" | "star" | "starlark" | "python3" => "py",
                    "mdx" | "mdown" | "qmd" => "md",
                    "csharp" | "csx" => "cs",
                    "cxx" | "c++" | "hxx" | "hpp" | "cu" | "cuh" | "ino" | "glsl" | "vert"
                    | "frag" | "hlsl" => "cpp",
                    "gradle" | "groovy" => "java",
                    "luau" => "lua",
                    "golang" => "go",
                    "postgresql" | "postgres" | "pgsql" | "mysql" | "sqlite" | "plsql" => "sql",
                    "zsh" | "bash" | "ksh" | "shell" | "shellscript" | "fish" | "dash" | "ash" => {
                        "sh"
                    }
                    "scss" | "sass" | "less" | "pcss" | "postcss" => "css",

                    _ => return None,
                },
            };
            SYNTAX.find_syntax_by_extension(fallback)
        })
}

// Keep local grammars in the same set so both renderers use the active theme.
fn build_syntax_set() -> SyntaxSet {
    let mut builder = SyntaxSet::load_defaults_newlines().into_builder();
    for (name, extensions, comment, keywords) in [
        (
            "PowerShell",
            "ps1 psm1 psd1 pwsh posh powershell",
            r"#.*|<#[\s\S]*?#>",
            "begin break catch class continue data do dynamicparam else elseif end enum exit filter finally for foreach from function if in param process return switch throw trap try until using while workflow",
        ),
        (
            "QML",
            "qml qmlproject qmltypes quickshell qmljs",
            r"//.*|/\*.*?\*/",
            "import pragma as property alias required default readonly signal component function enum var let const if else for of in while return new this switch case break try catch throw",
        ),
        (
            "GDScript",
            "gd gdscript",
            r"#.*",
            "extends class_name class func static var const signal enum if elif else for in while break continue match await return pass is as preload",
        ),
        (
            "Julia",
            "jl julia",
            r"#.*",
            "module using import export function macro struct mutable abstract type end if elseif else for in while begin let do try catch finally return break continue const where",
        ),
        (
            "Elixir",
            "ex exs elixir",
            r"#.*",
            "defmodule def defp defmacro defstruct defprotocol defimpl use import alias require fn do end if else unless case cond for with when try rescue after raise",
        ),
        (
            "Solidity",
            "sol solidity",
            r"//.*|/\*.*?\*/",
            "pragma solidity import contract interface library struct event function modifier mapping returns return public private internal external payable memory storage calldata view pure if else for while emit require revert",
        ),
        (
            "Protocol Buffer",
            "proto protobuf",
            r"//.*|/\*.*?\*/",
            "syntax package import option message enum service rpc returns stream reserved optional required repeated oneof map string int32 int64 bool bytes",
        ),
        (
            "CMake",
            "cmake cmakelists.txt",
            r"#.*",
            "if else elseif endif foreach endforeach function endfunction macro endmacro while endwhile return",
        ),
        (
            "Zig",
            "zig zon",
            r"//.*",
            "const var fn pub export extern struct union enum error return try catch defer errdefer if else for while switch break continue comptime test usingnamespace packed",
        ),
        (
            "Dart",
            "dart",
            r"//.*|/\*.*?\*/",
            "import export library part class extends implements mixin with static const final late var void async await return if else for in while switch case break new this super try catch throw required",
        ),
        (
            "Kotlin",
            "kt kts",
            r"//.*|/\*.*?\*/",
            "package import class object interface data enum sealed open abstract override private public internal suspend fun var val if else when for in while return try catch throw is as this super",
        ),
        (
            "Swift",
            "swift",
            r"//.*|/\*.*?\*/",
            "import class struct enum protocol extension func let var guard if else for in while switch case return public private static async await throws try catch self init",
        ),
        (
            "Nix",
            "nix",
            r"#.*|/\*.*?\*/",
            "let in with rec inherit if then else assert or import",
        ),
        (
            "Terraform",
            "tf tfvars hcl",
            r"#.*|//.*|/\*.*?\*/",
            "resource data variable output provider terraform module locals dynamic for in if",
        ),
        (
            "GraphQL",
            "graphql gql graphqls",
            r"#.*",
            "type input enum union scalar interface implements extend schema query mutation subscription fragment on directive",
        ),
        ("TOML", "toml", r"#.*", ""),
        (
            "Configuration",
            "ini cfg conf properties env apache apacheconf httpd nginx systemd sshconfig sshdconfig dotenv gitconfig dosini",
            r"#.*|^[ \t]*;.*",
            "",
        ),
        (
            "Dockerfile",
            "dockerfile containerfile",
            r"#.*",
            "from run cmd label expose env add copy entrypoint volume user workdir arg onbuild stopsignal healthcheck shell as",
        ),
    ] {
        let mut start = Context::new(false);
        let scope = format!("source.{}", extensions.split_whitespace().next().unwrap())
            .parse()
            .unwrap();
        start.meta_content_scope.push(scope);
        let mut rule = |pattern: &str, style: &str| {
            start.patterns.push(Pattern::Match(MatchPattern::new(
                false,
                pattern.into(),
                vec![style.parse().unwrap()],
                None,
                MatchOperation::None,
                None,
            )));
        };
        rule(comment, "comment");
        rule(
            r#""(?:\\.|\x60.|[^"\\])*"|'(?:''|\\.|[^'\\])*'"#,
            "string.quoted",
        );
        if name == "Configuration" {
            rule(r"^[ \t]*\[[^\]\n]+\]", "entity.name.function");
            rule(
                r"^[ \t]*</?[A-Za-z][\w.-]*|^[ \t]*[\w.*@/-]+",
                "keyword.control",
            );
            rule(r"(?i)\b(?:yes|no|on|off|true|false)\b", "constant.language");
            rule(r"[$%]\{?\w+\}?", "variable.other");
            rule(r#"[^\s=,:{};|&"'#]+"#, "string.unquoted");
        }
        if name == "PowerShell" {
            rule(r"(?i)\$(?:true|false|null)\b", "constant.language");
            rule(r"\$(?:\{[^}]+\}|[\w:]+|[?^$])", "variable.other");
            rule(r"\b[A-Za-z]+-[\w-]+", "support.function");
            rule(r"-[A-Za-z][\w-]*", "keyword.operator");
            rule(r"\[[\w.]+\]", "storage.type");
        }
        if !keywords.is_empty() {
            let flags = if matches!(name, "PowerShell" | "Dockerfile") {
                "(?i)"
            } else {
                ""
            };
            rule(
                &format!(r"{flags}\b(?:{})\b", keywords.replace(' ', "|")),
                "keyword.control",
            );
        }
        rule(
            r"\b(?:true|false|null|undefined|nil)\b",
            "constant.language",
        );
        rule(r"\b(?:0x[\da-fA-F]+|\d+(?:\.\d+)?)\b", "constant.numeric");
        rule(r"\b\w+(?=\s*[:=])", "variable.other");
        rule(r"\b[A-Z]\w*", "storage.type");
        rule(r"\b\w+(?=\s*\()", "entity.name.function");
        builder.add(SyntaxDefinition {
            name: name.into(),
            file_extensions: extensions.split_whitespace().map(String::from).collect(),
            scope,
            first_line_match: (name == "PowerShell")
                .then(|| r"^#!.*\b(?:pwsh|powershell)\b".into()),
            hidden: false,
            variables: Default::default(),
            contexts: [("__start".into(), start)].into(),
        });
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff_syntax::DiffHighlighter;

    #[test]
    fn highlights_tokens_on_both_sides() {
        for (path, line, token) in [
            ("install.PS1", "Get-ChildItem -Path $HOME", "Get-ChildItem"),
            ("mod.psm1", "Write-Host $message", "$message"),
            ("data.psd1", "@{ Active = $true }", "$true"),
            ("shell.qml", "import Quickshell", "import"),
            ("Bar.qml", "PanelWindow {", "PanelWindow"),
            ("Bar.qml", "    implicitHeight: 40", "implicitHeight"),
            ("script", "#!/usr/bin/env pwsh", "#!/usr/bin/env pwsh"),
            ("CMakeLists.txt", "project(eirene)", "project"),
            ("main.tf", "resource \"test\" {", "resource"),
            ("app.ts", "const value = 42;", "42"),
            ("lib.rs", "let value = 42;", "42"),
        ] {
            let mut highlighter = DiffHighlighter::new(path);
            for sign in ['-', '+'] {
                let spans = highlighter.spans(sign, line);
                assert!(
                    spans.iter().any(|(range, _)| &line[range.clone()] == token),
                    "{path} {token} {spans:?}"
                );
            }
        }
    }

    #[test]
    fn config_labels_color_directives_in_chat() {
        let theme = crate::chat_markdown::syntax_theme();
        for (label, line, directive) in [
            (".htaccess", "RewriteEngine On", "RewriteEngine"),
            ("apache", "AllowOverride All", "AllowOverride"),
            ("nginx", "listen 443 ssl;", "listen"),
            ("/etc/default/grub", "GRUB_TIMEOUT=5", "GRUB_TIMEOUT"),
            ("systemd", "[Service]", "[Service]"),
            ("sshd_config", "PermitRootLogin no", "PermitRootLogin"),
            ("app.service", "Restart=always", "Restart"),
        ] {
            let syntax = for_label(label).unwrap();
            let mut highlighter = syntect::easy::HighlightLines::new(syntax, theme);
            let spans = highlighter.highlight_line(line, &SYNTAX).unwrap();
            assert!(
                spans.iter().any(|(style, text)| *text == directive
                    && Some(style.foreground) != theme.settings.foreground),
                "{label}: {spans:?}"
            );
        }
    }

    #[test]
    fn paths_preserve_script_and_template_grammars() {
        for (path, ext) in [
            ("/etc/init.d/web", "sh"),
            ("/etc/cron.d/script.py", "py"),
            ("/etc/nginx/sites-enabled/template.j2", "html"),
            (".clang-format", "yaml"),
            ("Pipfile.lock", "json"),
            ("client.AXAML", "xml"),
            ("library.cppm", "cpp"),
        ] {
            assert_eq!(
                for_label(path).unwrap().name,
                for_label(ext).unwrap().name,
                "{path}"
            );
        }
    }

    #[test]
    fn labels_and_extensions() {
        for label in "powershell pwsh ps1 .PSM1 psd1 quickshell QML shell.qml qmltypes zig dart kt swift nix graphql tf dockerfile toml typescript tsx react.tsx vue jsonc csproj pyi mdx csharp glsl luau golang postgres shell less Makefile".split_whitespace() {
            assert!(for_label(label).is_some(),"{label}");
        }
        assert!(for_label("unknownlang").is_none());
    }
}
