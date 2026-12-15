use reseetz_tls::userkey;
use std::path::PathBuf;

#[derive(clap::Subcommand)]
pub(crate) enum Command {
    /// Create the signing key (refuses to replace an existing one) and print its public key.
    New(Args),
    /// Load the signing key (refuses a group- or world-readable file) and print its public key.
    Show(Args),
}

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The key file. Default: `$XDG_CONFIG_HOME/reseetz/key.pk8`, else `~/.config/reseetz/key.pk8`.
    #[arg(long, env = "RESEETZ_KEY_FILE")]
    file: Option<PathBuf>,
}

impl Args {
    fn path(self) -> anyhow::Result<PathBuf> {
        if let Some(p) = self.file {
            return Ok(p);
        }
        let var = |name| std::env::var(name).ok();
        userkey::default_path(var("XDG_CONFIG_HOME").as_deref(), var("HOME").as_deref())
            .ok_or_else(|| anyhow::anyhow!("no key file: pass --file or set RESEETZ_KEY_FILE"))
    }
}

pub(crate) fn run(c: Command) -> anyhow::Result<()> {
    match c {
        Command::New(a) => {
            let path = a.path()?;
            let key = userkey::create(&path)?;
            eprintln!("wrote {} (readable only by you); never share it", path.display());
            println!("{}", key.public_hex());
        }
        Command::Show(a) => println!("{}", userkey::load(&a.path()?)?.public_hex()),
    }
    Ok(())
}
