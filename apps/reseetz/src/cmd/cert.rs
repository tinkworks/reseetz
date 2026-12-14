use std::path::PathBuf;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// DNS names / IPs the certificate is valid for (comma-separated).
    #[arg(long, value_delimiter = ',', default_value = "localhost,127.0.0.1,::1")]
    hosts: Vec<String>,
    /// Directory to write `cert.pem` and `key.pem` into.
    #[arg(long, default_value = "certs")]
    out: PathBuf,
}

pub(crate) fn run(a: Args) -> anyhow::Result<()> {
    let ss = reseetz_tls::self_signed(&a.hosts)?;
    let cert = a.out.join("cert.pem");
    let key = a.out.join("key.pem");
    super::write_atomic(&cert, ss.cert_pem.as_bytes())?;
    super::write_atomic(&key, ss.key_pem.as_bytes())?;
    match reseetz_tls::keyfile::restrict(&key) {
        Ok(()) => {}
        Err(e @ reseetz_tls::Error::Unavailable(_)) => eprintln!("warning: {e}; restrict access to {} yourself", key.display()),
        Err(e) => return Err(e.into()),
    }
    println!("wrote {} and {} for {}", cert.display(), key.display(), a.hosts.join(", "));
    Ok(())
}
