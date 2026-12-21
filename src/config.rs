use std::env;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_PORT: u16 = 44755;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OfficialMode {
    /// Every official tool listed under its own name.
    Full,
    /// Official tools reachable through `official` / `official_tools` only:
    /// same capabilities, a fraction of the context.
    Lazy,
    /// The most used official tools listed directly (trimmed), the rest lazy.
    Smart,
    /// No official server.
    Off,
}

impl OfficialMode {
    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "full" | "on" => Some(Self::Full),
            "lazy" => Some(Self::Lazy),
            "smart" => Some(Self::Smart),
            "off" | "none" | "0" => Some(Self::Off),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Lazy => "lazy",
            Self::Smart => "smart",
            Self::Off => "off",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub command: String,
    pub rest: Vec<String>,
    pub port: u16,
    pub official: OfficialMode,
    pub official_cmd: Option<String>,
    pub read_only: bool,
    pub exec: bool,
    pub timeout_secs: u64,
    pub place: Option<String>,
    /// minutes an unused official server stays running (0 = forever)
    pub official_idle_mins: u64,
    pub no_register: bool,
    pub opencloud_key: Option<String>,
    pub lune: Option<String>,
    /// start a hidden Studio on the headless file when a tool needs the engine
    pub background_studio: bool,
    pub studio_idle_mins: u64,
    pub studio_window: String,
    /// idleness before the background Studio is suspended, in ms (0 = never)
    pub studio_freeze_ms: u64,
    /// idleness before a suspended Studio also gives its memory back, in ms
    pub studio_trim_ms: u64,
}

fn env_nonblank(k: &str) -> Option<String> {
    env::var(k).ok().filter(|s| !s.trim().is_empty())
}

/// "1.5" seconds -> 1500 ms
fn secs_ms(s: &str) -> Option<u64> {
    s.trim().parse::<f64>().ok().filter(|v| *v >= 0.0).map(|v| (v * 1000.0) as u64)
}

fn truthy(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

pub const HELP: &str = "rust-roblox-mcp: fast Roblox Studio MCP server

USAGE
  rust-roblox-mcp [serve] [options]   run the MCP server on stdio (default)
  rust-roblox-mcp install             install: binary, Studio plugin, Claude Code registration
  rust-roblox-mcp selftest            check what this Studio allows the bridge to do
  rust-roblox-mcp update-reflection   refresh headless class/property data from the open Studio
  rust-roblox-mcp uninstall           remove the Studio bridge plugin
  rust-roblox-mcp doctor              check plugin, bridge, Studio and official MCP
  rust-roblox-mcp bench [n]           time n bridge round trips against open Studio
  rust-roblox-mcp plugin              print the plugin source

OPTIONS                         ENV
  --port <n>                    RRMCP_PORT          bridge port on 127.0.0.1 (44755)
  --official smart|full|lazy|off RRMCP_OFFICIAL     how official Studio MCP tools are exposed (smart)
  --official-idle <mins>        RRMCP_OFFICIAL_IDLE stop the official server after this idle time (10, 0 = never)
  --official-cmd <path>         RRMCP_OFFICIAL_CMD  official StudioMCP executable (auto-detected)
  --read-only                   RRMCP_READ_ONLY     refuse anything that changes the place
  --exec on|off                 RRMCP_EXEC          allow running Luau (on)
  --timeout <secs>              RRMCP_TIMEOUT       default per-call timeout (30)
  --place <file>                RRMCP_PLACE         open this .rbxl/.rbxlx headless at startup
                                                    (no Studio needed; tools edit the file)
  --opencloud-key <key>         RRMCP_OPENCLOUD_KEY Open Cloud API key for place publish
  --lune <path>                 RRMCP_LUNE          Lune executable for headless run (default: lune on PATH)
  --background-studio auto|off  RRMCP_BACKGROUND_STUDIO  start a hidden Studio when a tool needs the engine (auto)
  --studio-idle <mins>          RRMCP_STUDIO_IDLE   save and close that Studio after this idle time (10, 0 = never)
  --studio-window hidden|minimized|visible           RRMCP_STUDIO_WINDOW (hidden)
  --studio-freeze <secs>        RRMCP_STUDIO_FREEZE suspend that Studio after this idle time, also between
                                                    calls: 0 CPU/GPU; resumed in ms on the next call (0.25, 0 = never)
  --studio-trim <secs>          RRMCP_STUDIO_TRIM   once suspended this long, also give its RAM back (20)
  --no-register                                     install: do not register with Claude Code
";

impl Config {
    pub fn from_args() -> Config {
        let mut c = Config {
            command: "serve".into(),
            rest: vec![],
            port: env_nonblank("RRMCP_PORT").and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_PORT),
            official: env_nonblank("RRMCP_OFFICIAL")
                .and_then(|s| OfficialMode::parse(&s))
                .unwrap_or(OfficialMode::Smart),
            official_cmd: env_nonblank("RRMCP_OFFICIAL_CMD"),
            read_only: env_nonblank("RRMCP_READ_ONLY").map(|s| truthy(&s)).unwrap_or(false),
            exec: env_nonblank("RRMCP_EXEC").map(|s| s.trim() != "off").unwrap_or(true),
            timeout_secs: env_nonblank("RRMCP_TIMEOUT").and_then(|s| s.parse().ok()).unwrap_or(30),
            place: env_nonblank("RRMCP_PLACE"),
            official_idle_mins: env_nonblank("RRMCP_OFFICIAL_IDLE").and_then(|s| s.parse().ok()).unwrap_or(10),
            no_register: false,
            opencloud_key: env_nonblank("RRMCP_OPENCLOUD_KEY"),
            lune: env_nonblank("RRMCP_LUNE"),
            background_studio: env_nonblank("RRMCP_BACKGROUND_STUDIO").map(|s| s.trim() != "off").unwrap_or(true),
            studio_idle_mins: env_nonblank("RRMCP_STUDIO_IDLE").and_then(|s| s.parse().ok()).unwrap_or(10),
            studio_window: env_nonblank("RRMCP_STUDIO_WINDOW").unwrap_or_else(|| "hidden".into()),
            studio_freeze_ms: env_nonblank("RRMCP_STUDIO_FREEZE").and_then(|s| secs_ms(&s)).unwrap_or(250),
            studio_trim_ms: env_nonblank("RRMCP_STUDIO_TRIM").and_then(|s| secs_ms(&s)).unwrap_or(20_000),
        };
        let mut args: Vec<String> = Vec::new();
        for a in env::args().skip(1) {
            // accept --flag=value
            if a.starts_with("--") {
                if let Some((k, v)) = a.split_once('=') {
                    args.push(k.to_string());
                    args.push(v.to_string());
                    continue;
                }
            }
            args.push(a);
        }
        let mut i = 0;
        let mut positional = vec![];
        while i < args.len() {
            let a = args[i].clone();
            let mut val = || {
                i += 1;
                args.get(i).cloned().unwrap_or_default()
            };
            match a.as_str() {
                "--port" => c.port = val().parse().unwrap_or(DEFAULT_PORT),
                "--official" => {
                    let v = val();
                    c.official = OfficialMode::parse(&v).unwrap_or_else(|| {
                        eprintln!("--official must be full, lazy or off");
                        std::process::exit(2)
                    })
                }
                "--official-cmd" => c.official_cmd = Some(val()).filter(|s| !s.trim().is_empty()),
                "--read-only" => c.read_only = true,
                "--exec" => c.exec = val().trim() != "off",
                "--timeout" => c.timeout_secs = val().parse().unwrap_or(30),
                "--place" => c.place = Some(val()).filter(|s| !s.trim().is_empty()),
                "--official-idle" => c.official_idle_mins = val().parse().unwrap_or(10),
                "--no-register" => c.no_register = true,
                "--opencloud-key" => c.opencloud_key = Some(val()).filter(|s| !s.trim().is_empty()),
                "--lune" => c.lune = Some(val()).filter(|s| !s.trim().is_empty()),
                "--background-studio" => c.background_studio = val().trim() != "off",
                "--studio-idle" => c.studio_idle_mins = val().parse().unwrap_or(10),
                "--studio-window" => c.studio_window = val(),
                "--studio-freeze" => c.studio_freeze_ms = secs_ms(&val()).unwrap_or(250),
                "--studio-trim" => c.studio_trim_ms = secs_ms(&val()).unwrap_or(20_000),
                "-h" | "--help" => {
                    print!("{HELP}");
                    std::process::exit(0)
                }
                "-V" | "--version" => {
                    println!("rust-roblox-mcp {VERSION}");
                    std::process::exit(0)
                }
                s if s.starts_with("--") => {
                    eprintln!("unknown option {s}\n\n{HELP}");
                    std::process::exit(2)
                }
                _ => positional.push(a),
            }
            i += 1;
        }
        if let Some(first) = positional.first() {
            c.command = first.clone();
            c.rest = positional[1..].to_vec();
        }
        c
    }
}
