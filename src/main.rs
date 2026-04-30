use std::collections::BTreeMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};

use anyhow::{Context as _, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use directories::ProjectDirs;
use indicatif::{ProgressBar, ProgressState, ProgressStyle};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sia_storage::{
    AppKey, AppMetadata, Builder, DownloadOptions, Sdk, app_id, generate_recovery_phrase,
};
use tokio::fs;
use tokio::io::{self, AsyncWrite, AsyncWriteExt};

const APP_META: AppMetadata = AppMetadata {
    id: app_id!("8a93bfbe74fa311ad6f906af97deffbb2ff581b9b276e3e40cbf4979c2784e31"),
    name: "sget",
    description: "Command line tool for downloading Sia share links",
    service_url: "https://github.com/SiaFoundation/sget",
    logo_url: None,
    callback_url: None,
};

const DEFAULT_INDEXER: &str = "https://sia.storage";
const DEFAULT_PROFILE: &str = "default";

#[derive(Parser, Debug)]
#[command(name = "sget", version, about = "Download Sia share links")]
struct Cli {
    /// Profile to use. Each profile binds an app key to an indexer.
    #[arg(long, default_value = DEFAULT_PROFILE, global = true)]
    profile: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Authorize the app against an indexer and store the resulting key
    /// under the chosen profile.
    Login {
        /// Indexer URL to authorize against. Recorded on the profile.
        #[arg(long, default_value = DEFAULT_INDEXER)]
        indexer: String,

        /// Generate a new recovery phrase instead of prompting for one.
        #[arg(long)]
        new: bool,
    },
    /// Download a share link.
    Download {
        /// Output path. Use `-` (the default) to write to stdout.
        #[arg(short = 'o', long, default_value = "-")]
        output: String,

        /// The sia:// share link.
        url: String,
    },
    /// Download a share link, hash it, and report length and detected file type.
    Check {
        /// The sia:// share link.
        url: String,
    },
    /// List configured profiles.
    Profiles,
}

fn validate_profile_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("profile name cannot be empty");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        bail!("profile name may only contain ASCII letters, digits, '-', '_', '.'");
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct Config {
    #[serde(default)]
    profiles: BTreeMap<String, Profile>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Profile {
    indexer: String,
    /// 32-byte app key, hex-encoded.
    app_key: String,
}

fn config_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from("tech", "Sia", "sget")
        .ok_or_else(|| anyhow!("could not determine config directory"))?;
    Ok(dirs.config_dir().join("config.toml"))
}

async fn load_config() -> Result<Config> {
    let path = config_path()?;
    match fs::read_to_string(&path).await {
        Ok(text) => {
            toml::from_str(&text).with_context(|| format!("failed parsing {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("failed reading {}", path.display())),
    }
}

async fn save_config(config: &Config) -> Result<PathBuf> {
    let path = config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).await?;
    }
    let text = toml::to_string_pretty(config).context("failed serializing config")?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, text).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&tmp).await?.permissions();
        perms.set_mode(0o600);
        fs::set_permissions(&tmp, perms).await?;
    }
    fs::rename(&tmp, &path).await?;
    Ok(path)
}

async fn read_profile(profile: &str) -> Result<(String, AppKey)> {
    let config = load_config().await?;
    let p = config.profiles.get(profile).ok_or_else(|| {
        anyhow!("profile `{profile}` not found; run `sget --profile {profile} login` first")
    })?;
    let mut buf = [0u8; 32];
    hex::decode_to_slice(&p.app_key, &mut buf)
        .with_context(|| format!("profile `{profile}` has a malformed app key"))?;
    Ok((p.indexer.clone(), AppKey::import(buf)))
}

async fn upsert_profile(profile: &str, indexer: &str, key: &AppKey) -> Result<PathBuf> {
    let mut config = load_config().await?;
    config.profiles.insert(
        profile.to_string(),
        Profile {
            indexer: indexer.trim().to_string(),
            app_key: hex::encode(key.export()),
        },
    );
    save_config(&config).await
}

async fn login(profile: &str, indexer: &str, new: bool) -> Result<()> {
    let builder = Builder::new(indexer, APP_META).context("failed to create builder")?;
    let builder = builder
        .request_connection()
        .await
        .context("failed requesting connection")?;
    eprintln!(
        "Visit the following URL to authorize the app:\n  {}",
        builder.response_url()
    );
    eprintln!("Waiting for approval...");
    let builder = builder
        .wait_for_approval()
        .await
        .context("approval failed")?;
    eprintln!("Approved.");

    let phrase = if new {
        let phrase = generate_recovery_phrase();
        eprintln!("Generated recovery phrase (write it down):\n  {phrase}");
        phrase
    } else {
        rpassword::prompt_password("Recovery phrase: ")
            .context("failed reading recovery phrase")?
            .trim()
            .to_string()
    };

    let sdk = builder
        .register(&phrase)
        .await
        .context("registration failed")?;
    let path = upsert_profile(profile, indexer, sdk.app_key()).await?;
    eprintln!(
        "Profile `{profile}` saved to {} (indexer: {indexer})",
        path.display()
    );
    Ok(())
}

async fn connect(profile: &str) -> Result<Sdk> {
    let (indexer, app_key) = read_profile(profile).await?;
    let builder = Builder::new(&indexer, APP_META).context("failed to create builder")?;
    let sdk = builder
        .connected(&app_key)
        .await
        .context("failed connecting to indexer")?
        .ok_or_else(|| {
            anyhow!("app key for profile `{profile}` is not authenticated; run `sget --profile {profile} login`")
        })?;

    let account = sdk.account().await.context("failed loading account")?;
    if !account.ready {
        bail!(
            "account is not ready yet — the indexer is still propagating registration on the network; try again shortly"
        );
    }
    Ok(sdk)
}

async fn list_profiles() -> Result<()> {
    let config = load_config().await?;
    if config.profiles.is_empty() {
        eprintln!("No profiles configured. Run `sget login` to create one.");
        return Ok(());
    }
    let pad = config.profiles.keys().map(|n| n.len()).max().unwrap_or(0);
    for (name, profile) in &config.profiles {
        println!("  {name:<pad$}  {}", profile.indexer);
    }
    Ok(())
}

fn format_bits_per_sec(bytes_per_sec: f64) -> String {
    const UNITS: &[&str] = &["bps", "Kbps", "Mbps", "Gbps", "Tbps"];
    let mut value = bytes_per_sec * 8.0;
    let mut unit = UNITS[0];
    for u in UNITS {
        unit = u;
        if value < 1000.0 {
            break;
        }
        value /= 1000.0;
    }
    format!("{value:.2} {unit}")
}

fn progress_bar(size: u64) -> ProgressBar {
    let pb = ProgressBar::new(size);
    pb.set_style(
        ProgressStyle::with_template(
            "[{elapsed_precise}] [{wide_bar:.cyan/blue}] {bytes}/{total_bytes} ({bits_per_sec}, {eta})",
        )
        .unwrap()
        .progress_chars("=>-")
        .with_key(
            "bits_per_sec",
            |state: &ProgressState, w: &mut dyn std::fmt::Write| {
                let _ = write!(w, "{}", format_bits_per_sec(state.per_sec()));
            },
        ),
    );
    pb
}

async fn download_cmd(profile: &str, url: &str, output: &str) -> Result<()> {
    let sdk = connect(profile).await?;
    let object = sdk
        .shared_object(url)
        .await
        .context("failed loading shared object")?;

    let pb = progress_bar(object.size());
    let download = sdk.download(&object, DownloadOptions::default())?;
    let mut reader = pb.clone().wrap_async_read(download);

    if output == "-" {
        let mut stdout = tokio::io::stdout();
        io::copy(&mut reader, &mut stdout).await?;
        stdout.flush().await?;
    } else {
        let mut file = fs::File::create(output)
            .await
            .with_context(|| format!("failed to create {output}"))?;
        io::copy(&mut reader, &mut file).await?;
        file.flush().await?;
    }
    pb.finish_and_clear();
    Ok(())
}

/// AsyncWrite sink that hashes everything written to it, captures the first
/// 512 bytes for magic-byte detection, and tracks total length.
struct Inspector {
    hasher: Sha256,
    head: Vec<u8>,
    length: u64,
}

impl Inspector {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
            head: Vec::with_capacity(512),
            length: 0,
        }
    }
}

impl AsyncWrite for Inspector {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.hasher.update(buf);
        if self.head.len() < 512 {
            let take = (512 - self.head.len()).min(buf.len());
            self.head.extend_from_slice(&buf[..take]);
        }
        self.length += buf.len() as u64;
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn human_bytes(n: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = n as f64;
    let mut unit = UNITS[0];
    for u in UNITS {
        unit = u;
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
    }
    if unit == "B" {
        format!("{n} B")
    } else {
        format!("{value:.2} {unit}")
    }
}

async fn check_cmd(profile: &str, url: &str) -> Result<()> {
    let sdk = connect(profile).await?;
    let object = sdk
        .shared_object(url)
        .await
        .context("failed loading shared object")?;

    let pb = progress_bar(object.size());
    let download = sdk.download(&object, DownloadOptions::default())?;
    let mut reader = pb.clone().wrap_async_read(download);
    let mut inspector = Inspector::new();
    io::copy(&mut reader, &mut inspector).await?;
    pb.finish_and_clear();

    let digest = inspector.hasher.finalize();
    let kind = infer::get(&inspector.head);

    let slabs = object.slabs();
    let mut host_sectors: BTreeMap<String, usize> = BTreeMap::new();
    for slab in slabs {
        for sector in &slab.sectors {
            *host_sectors.entry(sector.host_key.to_string()).or_default() += 1;
        }
    }

    println!("Object");
    println!("  ID:        {}", object.id());
    println!(
        "  Size:      {} ({})",
        object.size(),
        human_bytes(object.size())
    );
    println!(
        "  Encoded:   {} ({})",
        object.encoded_size(),
        human_bytes(object.encoded_size())
    );
    println!("  Slabs:     {}", slabs.len());

    if !slabs.is_empty() {
        println!();
        println!("Slabs");
        for (i, slab) in slabs.iter().enumerate() {
            println!(
                "  #{:<3} {}-of-{:<3}  {} ({})",
                i,
                slab.min_shards,
                slab.sectors.len(),
                slab.length,
                human_bytes(slab.length as u64),
            );
        }
    }

    if !host_sectors.is_empty() {
        println!();
        println!("Hosts ({} unique)", host_sectors.len());
        let max_sectors = host_sectors.values().copied().max().unwrap_or(0);
        let pad = max_sectors.to_string().len();
        let mut sorted: Vec<_> = host_sectors.into_iter().collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (host, count) in sorted {
            let label = if count == 1 { "sector" } else { "sectors" };
            println!("  {count:>pad$} {label}  {host}");
        }
    }

    println!();
    println!("Content");
    println!(
        "  Length:    {} ({})",
        inspector.length,
        human_bytes(inspector.length)
    );
    println!("  SHA-256:   {}", hex::encode(digest));
    match kind {
        Some(t) => println!("  Type:      {} ({})", t.mime_type(), t.extension()),
        None => println!("  Type:      unknown"),
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::init();
    let cli = Cli::parse();
    validate_profile_name(&cli.profile)?;
    match cli.command {
        Command::Login { indexer, new } => login(&cli.profile, &indexer, new).await,
        Command::Download { output, url } => download_cmd(&cli.profile, &url, &output).await,
        Command::Check { url } => check_cmd(&cli.profile, &url).await,
        Command::Profiles => list_profiles().await,
    }
}
