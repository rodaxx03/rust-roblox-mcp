mod auth;
mod bridge;
mod config;
#[cfg(feature = "headless")]
mod headless;
#[cfg(not(feature = "headless"))]
#[path = "headless_stub.rs"]
mod headless;
#[cfg(feature = "headless")]
mod luapat;
#[cfg(feature = "headless")]
mod reflect;
mod luau_tick;
mod runners;
mod mcp;
mod official;
mod setup;
mod studio;
mod tools;

use config::{Config, OfficialMode};
use std::sync::Arc;

fn main() {
    #[cfg(feature = "headless")]
    reflect::use_local_db();
    let cfg = Config::from_args();
    let code = match cfg.command.as_str() {
        "serve" => {
            serve(cfg);
            0
        }
        "install" => setup::install(&cfg),
        "uninstall" => setup::uninstall(),
        "doctor" => setup::doctor(&cfg),
        "bench" => setup::bench(&cfg),
        "selftest" => setup::selftest(&cfg),
        "update-reflection" => setup::update_reflection(&cfg),
        "plugin" => {
            print!("{}", setup::plugin_source(cfg.port, &auth::token()));
            0
        }
        other => {
            eprintln!("unknown command '{other}'\n\n{}", config::HELP);
            2
        }
    };
    std::process::exit(code);
}

fn serve(cfg: Config) {
    let bridge = bridge::Bridge::connect(cfg.port);
    if !bridge.is_owner() {
        eprintln!("rust-roblox-mcp: relaying to the rust-roblox-mcp on port {}", bridge.port);
    } else if bridge.port != cfg.port {
        eprintln!("rust-roblox-mcp: port {} is taken by another program; using {}", cfg.port, bridge.port);
    }
    let official = if cfg.official == OfficialMode::Off {
        None
    } else {
        // started on first use, stopped again when idle
        let o = official::Official::new(&cfg, Box::new(mcp::notify_tools_changed));
        o.start_reaper();
        Some(o)
    };
    let headless = Arc::new(headless::Headless::default());
    if let Some(p) = &cfg.place {
        match headless.open(std::path::Path::new(p), false) {
            Ok(_) => eprintln!("rust-roblox-mcp: {p} open headless"),
            Err(e) => eprintln!("rust-roblox-mcp: cannot open {p}: {e}"),
        }
    }
    let app = Arc::new(tools::App { cfg, bridge, official, headless, bg: Default::default() });
    tools::recover_background(&app);
    {
        let bg = app.bg.clone();
        let _ = bridge::WAKE.set(Box::new(move || {
            bg.touch();
            bg.thaw();
        }));
    }
    tools::start_studio_reaper(&app);
    mcp::run(app.clone());
    // the client went away: never leave a hidden Studio behind
    tools::shutdown(&app);
}
