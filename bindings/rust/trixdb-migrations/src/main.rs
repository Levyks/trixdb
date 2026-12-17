use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use trixdb_migrations::{
    DEFAULT_RESOURCE_ROOT, Dialect, Error, MigrationInputs, fingerprint_bytes, package,
    verify_manifest, verify_package_dir,
};

const USAGE: &str = "\
trixdb-migrations - deterministic TrixDB migration input fingerprinting and resource packaging

USAGE:
  trixdb-migrations fingerprint [OPTIONS] [--output <manifest.json>]
  trixdb-migrations package [OPTIONS] --output-dir <dir> [--root <resource-root>]
  trixdb-migrations verify --manifest <manifest.json> [OPTIONS]
  trixdb-migrations verify --package-dir <resource-root-dir>

INPUT OPTIONS (fingerprint, package, verify --manifest):
  --migrations-dir <dir>       Directory containing .sql migrations (required)
  --dialect <mysql|oracle>     SQL dialect (required)
  --seed-dir <dir>             Directory of seed inputs; repeatable
  --seed <file>                Individual seed input; repeatable
  --config <key=value>         Resolved configuration entry; repeatable, later wins
  --config-file <file>         key=value file read before --config entries; repeatable
  --format-dep <id=version>    Format dependency identifier/version; repeatable

OUTPUT OPTIONS:
  --output <file>              Write canonical manifest bytes (fingerprint command)
  --output-dir <dir>           Output directory for packaged resources (package)
  --root <resource-root>       Resource root, default trixdb/migrations (package)
  --manifest <file>            Existing manifest to verify (verify)
  --package-dir <dir>          Staged resource root directory containing manifest.json (verify)

OTHER:
  -h, --help                   Show this help
  -V, --version                Show the crate version
";

fn main() -> ExitCode {
    match run(env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Help) => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Err(CliError::Version) => {
            println!("trixdb-migrations {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Err(CliError::Usage(message)) => {
            eprintln!("error: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
        Err(CliError::Application(error)) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

enum CliError {
    Help,
    Version,
    Usage(String),
    Application(Error),
}

impl From<Error> for CliError {
    fn from(error: Error) -> Self {
        CliError::Application(error)
    }
}

struct InputArgs {
    migrations_dir: Option<PathBuf>,
    dialect: Option<Dialect>,
    seed_dirs: Vec<PathBuf>,
    seed_files: Vec<PathBuf>,
    config_files: Vec<PathBuf>,
    config_values: Vec<String>,
    format_deps: Vec<String>,
}

impl InputArgs {
    fn new() -> Self {
        Self {
            migrations_dir: None,
            dialect: None,
            seed_dirs: Vec::new(),
            seed_files: Vec::new(),
            config_files: Vec::new(),
            config_values: Vec::new(),
            format_deps: Vec::new(),
        }
    }

    fn build(self) -> Result<MigrationInputs, CliError> {
        let migrations_dir = self
            .migrations_dir
            .ok_or_else(|| CliError::Usage("missing required --migrations-dir".to_string()))?;
        let dialect = self
            .dialect
            .ok_or_else(|| CliError::Usage("missing required --dialect".to_string()))?;
        let mut config = BTreeMap::new();
        let mut watch_paths = Vec::new();
        for config_file in self.config_files {
            let text = fs::read_to_string(&config_file).map_err(|source| Error::Io {
                path: config_file.clone(),
                source,
            })?;
            parse_config_file(&text, &config_file, &mut config)?;
            watch_paths.push(config_file);
        }
        for raw in self.config_values {
            let (key, value) = parse_pair(&raw, "--config")?;
            config.insert(key, value);
        }
        let mut format_dependencies = BTreeMap::new();
        for raw in self.format_deps {
            let (id, version) = parse_pair(&raw, "--format-dep")?;
            if format_dependencies.insert(id.clone(), version).is_some() {
                return Err(CliError::Usage(format!("duplicate --format-dep id {id:?}")));
            }
        }
        let mut inputs = MigrationInputs::new(migrations_dir, dialect);
        inputs.config = config;
        inputs.format_dependencies = format_dependencies;
        inputs.seed_dirs = self.seed_dirs;
        inputs.seed_files = self.seed_files;
        inputs.watch_paths = watch_paths;
        Ok(inputs)
    }
}

struct ParsedOptions {
    inputs: InputArgs,
    output: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    root: Option<String>,
    manifest: Option<PathBuf>,
    package_dir: Option<PathBuf>,
}

fn run(args: Vec<String>) -> Result<(), CliError> {
    if args.is_empty() {
        return Err(CliError::Usage("missing command".to_string()));
    }
    if matches!(args[0].as_str(), "-h" | "--help" | "help") {
        return Err(CliError::Help);
    }
    if matches!(args[0].as_str(), "-V" | "--version") {
        return Err(CliError::Version);
    }
    let command = args[0].as_str();
    let rest = &args[1..];
    match command {
        "fingerprint" => {
            let parsed = parse_options(rest, true)?;
            if parsed.output_dir.is_some()
                || parsed.root.is_some()
                || parsed.manifest.is_some()
                || parsed.package_dir.is_some()
            {
                return Err(CliError::Usage(
                    "fingerprint only accepts input options and --output".to_string(),
                ));
            }
            let inputs = parsed.inputs.build()?;
            let bytes = fingerprint_bytes(&inputs)?;
            if let Some(output) = parsed.output {
                if let Some(parent) = output.parent() {
                    fs::create_dir_all(parent).map_err(|source| Error::Io {
                        path: parent.to_path_buf(),
                        source,
                    })?;
                }
                fs::write(&output, &bytes).map_err(|source| Error::Io {
                    path: output.clone(),
                    source,
                })?;
            } else {
                use std::io::Write;
                std::io::stdout()
                    .write_all(&bytes)
                    .map_err(|source| Error::Io {
                        path: PathBuf::from("<stdout>"),
                        source,
                    })?;
            }
            Ok(())
        }
        "package" => {
            let parsed = parse_options(rest, true)?;
            if parsed.output.is_some() || parsed.manifest.is_some() || parsed.package_dir.is_some()
            {
                return Err(CliError::Usage(
                    "package accepts input options, --output-dir and --root".to_string(),
                ));
            }
            let output_dir = parsed
                .output_dir
                .ok_or_else(|| CliError::Usage("package requires --output-dir".to_string()))?;
            let root = parsed
                .root
                .unwrap_or_else(|| DEFAULT_RESOURCE_ROOT.to_string());
            let inputs = parsed.inputs.build()?;
            let manifest = package(&inputs, &output_dir, &root)?;
            println!(
                "packaged {} migration(s), {} seed(s), fingerprint {} -> {}",
                manifest.migrations.len(),
                manifest.seeds.len(),
                manifest.fingerprint,
                output_dir.join(root.replace('\\', "/")).display()
            );
            Ok(())
        }
        "verify" => {
            let parsed = parse_options(rest, true)?;
            if parsed.output.is_some() || parsed.root.is_some() {
                return Err(CliError::Usage(
                    "verify accepts --manifest with input options or --package-dir".to_string(),
                ));
            }
            match (parsed.manifest, parsed.package_dir, parsed.output_dir) {
                (Some(manifest_path), None, None) => {
                    let inputs = parsed.inputs.build()?;
                    let manifest = verify_manifest(&manifest_path, &inputs)?;
                    println!("manifest is current: {}", manifest.fingerprint);
                    Ok(())
                }
                (None, Some(package_dir), None) => {
                    if parsed.inputs.migrations_dir.is_some()
                        || parsed.inputs.dialect.is_some()
                        || !parsed.inputs.seed_dirs.is_empty()
                        || !parsed.inputs.seed_files.is_empty()
                        || !parsed.inputs.config_files.is_empty()
                        || !parsed.inputs.config_values.is_empty()
                        || !parsed.inputs.format_deps.is_empty()
                    {
                        return Err(CliError::Usage(
                            "verify --package-dir cannot be combined with input options"
                                .to_string(),
                        ));
                    }
                    let manifest = verify_package_dir(&package_dir)?;
                    println!(
                        "package is valid: {} migration(s), {} seed(s), fingerprint {}",
                        manifest.migrations.len(),
                        manifest.seeds.len(),
                        manifest.fingerprint
                    );
                    Ok(())
                }
                (None, None, Some(_)) => Err(CliError::Usage(
                    "verify requires --manifest or --package-dir".to_string(),
                )),
                _ => Err(CliError::Usage(
                    "verify requires exactly one of --manifest or --package-dir".to_string(),
                )),
            }
        }
        other => Err(CliError::Usage(format!("unknown command {other:?}"))),
    }
}

fn parse_options(args: &[String], input_options: bool) -> Result<ParsedOptions, CliError> {
    let mut parsed = ParsedOptions {
        inputs: InputArgs::new(),
        output: None,
        output_dir: None,
        root: None,
        manifest: None,
        package_dir: None,
    };
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" => return Err(CliError::Help),
            "--migrations-dir" if input_options => {
                parsed.inputs.migrations_dir =
                    Some(PathBuf::from(next_value(args, &mut index, arg)?));
            }
            "--dialect" if input_options => {
                let value = next_value(args, &mut index, arg)?;
                parsed.inputs.dialect =
                    Some(Dialect::parse(&value).map_err(CliError::Application)?);
            }
            "--seed-dir" if input_options => {
                parsed
                    .inputs
                    .seed_dirs
                    .push(PathBuf::from(next_value(args, &mut index, arg)?));
            }
            "--seed" if input_options => {
                parsed
                    .inputs
                    .seed_files
                    .push(PathBuf::from(next_value(args, &mut index, arg)?));
            }
            "--config" if input_options => {
                parsed
                    .inputs
                    .config_values
                    .push(next_value(args, &mut index, arg)?);
            }
            "--config-file" if input_options => {
                parsed
                    .inputs
                    .config_files
                    .push(PathBuf::from(next_value(args, &mut index, arg)?));
            }
            "--format-dep" if input_options => {
                parsed
                    .inputs
                    .format_deps
                    .push(next_value(args, &mut index, arg)?);
            }
            "--output" => {
                parsed.output = Some(PathBuf::from(next_value(args, &mut index, arg)?));
            }
            "--output-dir" => {
                parsed.output_dir = Some(PathBuf::from(next_value(args, &mut index, arg)?));
            }
            "--root" => {
                parsed.root = Some(next_value(args, &mut index, arg)?);
            }
            "--manifest" => {
                parsed.manifest = Some(PathBuf::from(next_value(args, &mut index, arg)?));
            }
            "--package-dir" => {
                parsed.package_dir = Some(PathBuf::from(next_value(args, &mut index, arg)?));
            }
            unknown => {
                return Err(CliError::Usage(format!(
                    "unknown or misplaced option {unknown:?}"
                )));
            }
        }
        index += 1;
    }
    Ok(parsed)
}

fn next_value(args: &[String], index: &mut usize, option: &str) -> Result<String, CliError> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| CliError::Usage(format!("{option} requires a value")))
}

fn parse_pair(raw: &str, option: &str) -> Result<(String, String), CliError> {
    let separator = raw
        .find('=')
        .ok_or_else(|| CliError::Usage(format!("{option} expects key=value, got {raw:?}")))?;
    let key = raw[..separator].trim();
    let value = raw[separator + 1..].trim();
    if key.is_empty() {
        return Err(CliError::Usage(format!(
            "{option} has an empty key/identifier"
        )));
    }
    if value.is_empty() {
        return Err(CliError::Usage(format!(
            "{option} has an empty value/version"
        )));
    }
    Ok((key.to_string(), value.to_string()))
}

fn parse_config_file(
    text: &str,
    path: &std::path::Path,
    config: &mut BTreeMap<String, String>,
) -> Result<(), CliError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (line_number, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(separator) = trimmed.find('=') else {
            return Err(CliError::Usage(format!(
                "{}:{}: expected key=value",
                path.display(),
                line_number + 1
            )));
        };
        let key = trimmed[..separator].trim();
        let value = trimmed[separator + 1..].trim();
        if key.is_empty() {
            return Err(CliError::Usage(format!(
                "{}:{}: empty config key",
                path.display(),
                line_number + 1
            )));
        }
        config.insert(key.to_string(), value.to_string());
    }
    Ok(())
}
