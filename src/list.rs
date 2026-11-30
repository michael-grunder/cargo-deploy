use crate::{config::Config, install, output};

/// `cargo deploy list`: a table of destinations and groups.
pub fn run(config: &Config) {
    output::heading(&format!("Deployment targets ({})", config.hosts.len()));
    if config.hosts.is_empty() {
        empty();
        return;
    }
    let rows: Vec<_> = config
        .hosts
        .iter()
        .map(|(name, host)| {
            let builder = &config.builders[&host.builder];
            [
                name.clone(),
                host.address(name).to_owned(),
                host.builder.clone(),
                builder.target.as_deref().unwrap_or("native").into(),
                install::directory_label(host.install_dir(&config.defaults)),
            ]
        })
        .collect();
    output::table(
        [
            "TARGET",
            "SSH HOST",
            "BUILDER",
            "RUST TARGET",
            "INSTALL DIR",
        ],
        &rows,
    );
    if !config.groups.is_empty() {
        println!();
        output::heading("Groups");
        let groups: Vec<_> = config
            .groups
            .iter()
            .map(|(name, hosts)| [name.clone(), hosts.join(", ")])
            .collect();
        output::table(["GROUP", "TARGETS"], &groups);
    }
}

pub fn empty() {
    output::notice("No targets configured.");
    println!("Add one or more hosts with: cargo deploy add <SSH-HOST>...");
    println!("For example: cargo deploy add hydra pi5");
}

/// `--list-hosts`: one plain line per destination.
pub fn hosts(config: &Config) {
    for (name, host) in &config.hosts {
        println!(
            "{name:<16} builder={:<16} host={}",
            host.builder,
            host.address(name)
        );
    }
}

/// `--list-builders`: one plain line per builder.
pub fn builders(config: &Config) {
    for (name, builder) in &config.builders {
        println!(
            "{name:<16} host={:<16} target={}",
            builder.host,
            builder.target.as_deref().unwrap_or("native")
        );
    }
}
