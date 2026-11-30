use crate::{config::Config, output};

pub fn run(config: &Config) {
    output::heading(&format!("Deployment targets ({})", config.hosts.len()));
    if config.hosts.is_empty() {
        println!(
            "No targets configured. Add one with: cargo deploy add <SSH-HOST>"
        );
        return;
    }
    let rows: Vec<_> = config
        .hosts
        .iter()
        .map(|(name, host)| {
            let builder = &config.builders[&host.builder];
            [
                name.clone(),
                host.host.as_ref().unwrap_or(name).clone(),
                host.builder.clone(),
                builder.target.as_deref().unwrap_or("native").into(),
                host.install_dir
                    .as_ref()
                    .unwrap_or(&config.defaults.install_dir)
                    .display()
                    .to_string(),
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
