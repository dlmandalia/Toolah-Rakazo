use std::{env, process::Command};

pub fn args() -> Vec<String> {
    let mut args = if env::var_os("PGSERVICE").is_some() || env::var_os("PGHOST").is_some() {
        vec![env::var("BULLION_PSQL").unwrap_or_else(|_| "psql".into())]
    } else {
        let mut args: Vec<String> = if cfg!(windows) {
            ["wsl", "-d", "Ubuntu", "--exec"].into_iter().map(str::to_owned).collect()
        } else {
            Vec::new()
        };
        args.extend(["docker", "exec", "-i"].into_iter().map(str::to_owned));
        args.push(env::var("BULLION_PG_CONTAINER").expect("installer must set BULLION_PG_CONTAINER"));
        args.extend(["psql", "-U", "postgres", "-d", "bullion_trial"].into_iter().map(str::to_owned));
        args
    };
    args.extend(["-XqAt", "-v", "ON_ERROR_STOP=1"].into_iter().map(str::to_owned));
    args
}

#[allow(dead_code)]
pub fn command() -> Command {
    let args = args();
    let mut command = Command::new(&args[0]);
    command.args(&args[1..]);
    command
}
