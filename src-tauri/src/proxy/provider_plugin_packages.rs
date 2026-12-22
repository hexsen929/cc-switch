//! Package installation and launch preparation for OpenCode Provider plugins.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde_json::{json, Value};

use super::{
    provider_plugin_rpc::ProviderPluginLaunchSpec,
    provider_plugins::{InstalledProviderPlugin, ProviderPluginEngine},
};

const NPM_REGISTRY_ORIGIN: &str = "https://registry.npmjs.org";
const NPM_INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
const EMBEDDED_PROVIDER_HOST: &str = include_str!("provider_plugin_host.mjs");
const EMBEDDED_PROVIDER_MODULES: &[(&str, &str)] = &[
    (
        "magpie_pi_provider.mjs",
        include_str!("magpie_pi_provider.mjs"),
    ),
    (
        "magpie_gateway_contract.mjs",
        include_str!("magpie_gateway_contract.mjs"),
    ),
    (
        "magpie_signin_alerts.mjs",
        include_str!("magpie_signin_alerts.mjs"),
    ),
    (
        "magpie_reported_calls.mjs",
        include_str!("magpie_reported_calls.mjs"),
    ),
];

fn materialize_provider_host(root: &Path) -> Result<PathBuf, String> {
    private_directory(root)?;
    // Publish dependencies first. An existing host may keep running while the
    // next process is prepared, and every fresh launch must find all imports.
    for (filename, source) in EMBEDDED_PROVIDER_MODULES {
        let target = root.join(filename);
        if std::fs::read_to_string(&target).ok().as_deref() != Some(*source) {
            crate::config::atomic_write_private(&target, source.as_bytes())
                .map_err(|_| format!("Could not install Provider host module {filename}"))?;
        }
    }
    let host = root.join("provider-host.mjs");
    if std::fs::read_to_string(&host).ok().as_deref() != Some(EMBEDDED_PROVIDER_HOST) {
        crate::config::atomic_write_private(&host, EMBEDDED_PROVIDER_HOST.as_bytes())
            .map_err(|_| "Could not install the OpenCode Provider host".to_owned())?;
    }
    Ok(host)
}

pub fn valid_package_source(source: &str) -> bool {
    if source.is_empty()
        || source.len() > 512
        || source.chars().any(char::is_control)
        || source.contains(['?', '#'])
        || source.starts_with('-')
    {
        return false;
    }
    if Path::new(source).is_absolute() {
        return true;
    }
    let (name, version) = if let Some(scoped) = source.strip_prefix('@') {
        let Some((name, version)) = scoped.rsplit_once('@') else {
            return false;
        };
        let Some((scope, package)) = name.split_once('/') else {
            return false;
        };
        if !valid_package_segment(scope) || !valid_package_segment(package) {
            return false;
        }
        (format!("@{scope}/{package}"), version)
    } else {
        let Some((name, version)) = source.rsplit_once('@') else {
            return false;
        };
        if !valid_package_segment(name) {
            return false;
        }
        (name.to_owned(), version)
    };
    !name.is_empty() && semver::Version::parse(version).is_ok()
}

fn valid_package_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
}

fn package_name(source: &str) -> Option<&str> {
    if source.starts_with('@') {
        let slash = source.find('/')?;
        let version = source[slash..].rfind('@')? + slash;
        Some(&source[..version])
    } else {
        Some(source.rsplit_once('@')?.0)
    }
}

/// Return a package directory that was already prepared in the managed plugin
/// store, without installing or executing any package scripts.
pub(crate) fn prepared_package_directory(
    plugin_id: &str,
    plugin: &InstalledProviderPlugin,
) -> Result<PathBuf, String> {
    if Path::new(plugin_id).components().count() != 1
        || !plugin_id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
    {
        return Err("The installed plugin identifier is invalid".to_owned());
    }
    let package = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.package.as_ref())
        .ok_or_else(|| "Provider plugin has no package runtime".to_owned())?;
    let target = if Path::new(&package.source).is_absolute() {
        std::fs::canonicalize(&package.source)
            .map_err(|_| "The selected local Provider package path is unavailable".to_owned())?
    } else {
        if !valid_package_source(&package.source) {
            return Err("The installed package source is invalid".to_owned());
        }
        let root = crate::config::get_app_config_dir()
            .join("provider-plugins")
            .join(plugin_id);
        let plugin_root = root
            .canonicalize()
            .map_err(|_| "The package has not been prepared by its runtime".to_owned())?;
        let node_modules = root.join("npm").join("node_modules");
        let node_modules = node_modules
            .canonicalize()
            .map_err(|_| "The package has not been prepared by its runtime".to_owned())?;
        if !node_modules.starts_with(&plugin_root)
            || !marker_matches(
                &root.join("npm").join("cc-switch-source.txt"),
                &package.source,
            )
        {
            return Err("The package has not been prepared by its runtime".to_owned());
        }
        let target = node_modules.join(
            package_name(&package.source).ok_or_else(|| "Invalid npm package name".to_owned())?,
        );
        let target = target
            .canonicalize()
            .map_err(|_| "The package has not been prepared by its runtime".to_owned())?;
        if !target.starts_with(&node_modules) {
            return Err("The installed package path escapes its plugin directory".to_owned());
        }
        target
    };
    let target = if target.is_file() {
        target
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "The installed package file has no parent directory".to_owned())?
    } else {
        target
    };
    if !target.is_dir() {
        return Err("The installed Provider package directory is unavailable".to_owned());
    }
    Ok(target)
}

fn private_directory(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|_| "Could not create the private Provider plugin directory".to_owned())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| "Could not restrict Provider plugin directory permissions".to_owned())?;
    }
    Ok(())
}

fn executable_candidates(name: &str) -> Vec<PathBuf> {
    let home = crate::config::get_home_dir();
    let mut roots =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>();
    roots.extend([
        home.join(".local/bin"),
        home.join(".cargo/bin"),
        home.join(".volta/bin"),
        home.join(".bun/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
    ]);
    for root_name in [".nvm/versions/node", ".fnm/node-versions"] {
        if let Ok(entries) = std::fs::read_dir(home.join(root_name)) {
            for entry in entries.flatten() {
                roots.push(entry.path().join("bin"));
                roots.push(entry.path().join("installation/bin"));
            }
        }
    }
    let mut candidates = Vec::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        #[cfg(windows)]
        let suffixes = [".exe", ".cmd", ".bat", ""];
        #[cfg(not(windows))]
        let suffixes = [""];
        for suffix in suffixes {
            let path = root.join(format!("{name}{suffix}"));
            if path.is_file() && !candidates.contains(&path) {
                candidates.push(path);
            }
        }
    }
    candidates
}

fn resolve_executable(name: &str) -> Result<PathBuf, String> {
    executable_candidates(name)
        .into_iter()
        .next()
        .ok_or_else(|| {
            format!("{name} was not found. Install Node.js or Bun, then restart CC Switch.")
        })
}

fn append_platform_env(command: &mut tokio::process::Command) {
    #[cfg(windows)]
    for key in [
        "SystemRoot",
        "WINDIR",
        "ComSpec",
        "TEMP",
        "TMP",
        "ProgramFiles",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(not(windows))]
    for key in ["LANG", "LC_ALL", "TMPDIR", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
}

fn resolve_node_npm_cli(node: &Path) -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    for npm in executable_candidates("npm") {
        let path = std::fs::canonicalize(&npm).unwrap_or(npm.clone());
        if path.extension().is_some_and(|extension| extension == "js") {
            candidates.push(path);
        }
        let parent = npm.parent().unwrap_or_else(|| Path::new("."));
        candidates.extend([
            parent.join("node_modules/npm/bin/npm-cli.js"),
            parent.join("../node_modules/npm/bin/npm-cli.js"),
        ]);
    }
    if let Some(parent) = node.parent() {
        candidates.extend([
            parent.join("node_modules/npm/bin/npm-cli.js"),
            parent.join("../lib/node_modules/npm/bin/npm-cli.js"),
            parent.join("../node_modules/npm/bin/npm-cli.js"),
        ]);
    }
    candidates
        .into_iter()
        .map(|path| std::fs::canonicalize(&path).unwrap_or(path))
        .find(|path| path.is_file())
        .ok_or_else(|| "npm is not installed with the selected Node.js runtime".to_owned())
}

fn package_registry_is_granted(plugin: &InstalledProviderPlugin) -> bool {
    let requests = &plugin.bundle.manifest.permissions.network_origins;
    let grants = &plugin.granted_permissions.network_origins;
    requests.iter().any(|origin| origin == NPM_REGISTRY_ORIGIN)
        && grants.iter().any(|origin| origin == NPM_REGISTRY_ORIGIN)
}

async fn install_npm_package(
    node: &Path,
    npm_cli: &Path,
    package: &str,
    install_dir: &Path,
    home: &Path,
) -> Result<(), String> {
    private_directory(install_dir)?;
    let mut command = tokio::process::Command::new(node);
    command
        .arg(npm_cli)
        .args(["install", "--prefix"])
        .arg(install_dir)
        .args(["--save-exact", "--no-audit", "--no-fund", package])
        .env_clear()
        .env("PATH", effective_path(node))
        .env("HOME", home)
        .env("NPM_CONFIG_USERCONFIG", home.join("npmrc"))
        .env("NPM_CONFIG_REGISTRY", NPM_REGISTRY_ORIGIN)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(proxy) = crate::proxy::http_client::get_current_proxy_url() {
        command
            .env("HTTP_PROXY", &proxy)
            .env("HTTPS_PROXY", &proxy)
            .env("ALL_PROXY", proxy);
    }
    append_platform_env(&mut command);
    let child = command
        .spawn()
        .map_err(|_| "Could not start npm to install the Provider package".to_owned())?;
    let output = tokio::time::timeout(NPM_INSTALL_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| "Provider package installation timed out".to_owned())?
        .map_err(|_| "Could not finish Provider package installation".to_owned())?;
    if output.status.success() {
        Ok(())
    } else {
        Err("npm could not install the selected Provider package. Check its version and registry access.".into())
    }
}

async fn install_bun_package(
    bun: &Path,
    package: &str,
    install_dir: &Path,
    home: &Path,
) -> Result<(), String> {
    private_directory(install_dir)?;
    let mut command = tokio::process::Command::new(bun);
    command
        .current_dir(install_dir)
        .args(["add", package])
        .env_clear()
        .env("PATH", effective_path(bun))
        .env("HOME", home)
        .env("BUN_CONFIG_REGISTRY", NPM_REGISTRY_ORIGIN)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(proxy) = crate::proxy::http_client::get_current_proxy_url() {
        command
            .env("HTTP_PROXY", &proxy)
            .env("HTTPS_PROXY", &proxy)
            .env("ALL_PROXY", proxy);
    }
    append_platform_env(&mut command);
    let child = command
        .spawn()
        .map_err(|_| "Could not start Bun to install the Provider package".to_owned())?;
    let output = tokio::time::timeout(NPM_INSTALL_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| "Provider package installation timed out".to_owned())?
        .map_err(|_| "Could not finish Provider package installation".to_owned())?;
    if output.status.success() {
        Ok(())
    } else {
        Err("Bun could not install the selected Provider package. Check its version and registry access.".into())
    }
}

fn marker_matches(marker: &Path, source: &str) -> bool {
    std::fs::read_to_string(marker).is_ok_and(|value| value == source)
}

async fn supports_node_20(node: &Path) -> bool {
    let mut command = tokio::process::Command::new(node);
    command
        .arg("--version")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    append_platform_env(&mut command);
    let output = command.output().await;
    let Ok(output) = output else { return false };
    let version = String::from_utf8_lossy(&output.stdout);
    version
        .trim()
        .trim_start_matches('v')
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| output.status.success() && major >= 20)
}

async fn resolve_node_20() -> Result<PathBuf, String> {
    for candidate in executable_candidates("node") {
        if supports_node_20(&candidate).await {
            return Ok(candidate);
        }
    }
    Err("OpenCode Provider packages require Node.js 20 or later".into())
}

fn effective_path(runtime_program: &Path) -> OsString {
    let mut paths = Vec::new();
    if let Some(parent) = runtime_program.parent().filter(|parent| parent.is_dir()) {
        paths.push(parent.to_path_buf());
    }
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default())
}

/// Ensure a package runtime's local files are present and return its launch
/// payload without starting the embedded Provider host. Callers must gate this
/// behind the already-recorded process-execution grant.
pub(crate) async fn prepare_package(
    plugin_id: &str,
    plugin: &InstalledProviderPlugin,
) -> Result<(PathBuf, Value), String> {
    let runtime = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .ok_or_else(|| "Provider plugin has no runtime".to_owned())?;
    let package = runtime
        .package
        .as_ref()
        .ok_or_else(|| "Provider plugin has no OpenCode package".to_owned())?;
    if !valid_package_source(&package.source) {
        return Err("Use an absolute local package path or pin an exact npm version such as @scope/name@1.2.3.".into());
    }
    let root = crate::config::get_app_config_dir()
        .join("provider-plugins")
        .join(plugin_id);
    let storage = root.join("data");
    private_directory(&storage)?;

    let target = if Path::new(&package.source).is_absolute() {
        let path = PathBuf::from(&package.source);
        if !path.exists() {
            return Err("The selected local Provider package path does not exist".into());
        }
        path
    } else {
        if !package_registry_is_granted(plugin) {
            return Err(format!(
                "Approve {NPM_REGISTRY_ORIGIN} in the plugin permissions before npm installation."
            ));
        }
        let install_dir = root.join("npm");
        let marker = install_dir.join("cc-switch-source.txt");
        let target = install_dir.join("node_modules").join(
            package_name(&package.source).ok_or_else(|| "Invalid npm package name".to_owned())?,
        );
        if !marker_matches(&marker, &package.source) || !target.exists() {
            let npm_home = root.join("npm-home");
            private_directory(&npm_home)?;
            match package.runtime {
                ProviderPluginEngine::Node => {
                    let node = resolve_node_20().await?;
                    let npm_cli = resolve_node_npm_cli(&node)?;
                    install_npm_package(&node, &npm_cli, &package.source, &install_dir, &npm_home)
                        .await?;
                }
                ProviderPluginEngine::Bun => {
                    let bun = resolve_executable("bun")?;
                    install_bun_package(&bun, &package.source, &install_dir, &npm_home).await?;
                }
            }
            crate::config::atomic_write_private(&marker, package.source.as_bytes())
                .map_err(|_| "Could not record the installed Provider version".to_owned())?;
        }
        target
    };
    if !target.exists() {
        return Err("The installed Provider package could not be found".into());
    }

    let host = materialize_provider_host(&root)?;
    let plugin_settings = if plugin
        .granted_permissions
        .secret_scopes
        .contains(&super::provider_plugins::ProviderPluginSecretScope::PluginSettings)
    {
        plugin.settings_config.clone()
    } else {
        json!({})
    };
    let init = json!({
        "target": target,
        "storageDir": storage,
        "providerId": package.provider_id,
        "options": package.options,
        "pluginSettings": plugin_settings,
        "gatewayHooksGranted": plugin.granted_permissions.gateway_hooks,
        "pluginId": plugin_id,
        "bundleVersion": plugin.bundle.manifest.version
    });
    Ok((host, init))
}

pub async fn prepare_runtime(
    plugin_id: &str,
    plugin: &InstalledProviderPlugin,
) -> Result<ProviderPluginLaunchSpec, String> {
    if !plugin.enabled || !plugin.granted_permissions.process_execution {
        return Err("Plugin execution has not been granted".into());
    }
    let runtime = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .ok_or_else(|| "Provider plugin has no runtime".to_owned())?;
    if let Some(package) = &runtime.package {
        let (host, init) = prepare_package(plugin_id, plugin).await?;
        let program = match package.runtime {
            ProviderPluginEngine::Node => resolve_node_20().await?,
            ProviderPluginEngine::Bun => resolve_executable("bun")?,
        };
        let data = crate::config::get_app_config_dir()
            .join("provider-plugins")
            .join(plugin_id)
            .join("data");
        let env = isolated_runtime_env(&data, &program);
        return Ok(ProviderPluginLaunchSpec {
            program,
            args: vec![host.into_os_string()],
            env,
            init,
            fingerprint: plugin.content_sha256.clone(),
        });
    }

    if runtime.command.trim().is_empty() || !Path::new(&runtime.command).is_absolute() {
        return Err("Custom Provider runtime command must be an absolute path".into());
    }
    Ok(ProviderPluginLaunchSpec {
        program: PathBuf::from(&runtime.command),
        args: runtime.args.iter().map(OsString::from).collect(),
        env: isolated_runtime_env(
            &crate::config::get_app_config_dir()
                .join("provider-plugins")
                .join(plugin_id)
                .join("data"),
            Path::new(&runtime.command),
        ),
        init: Value::Null,
        fingerprint: plugin.content_sha256.clone(),
    })
}

fn isolated_runtime_env(home: &Path, runtime_program: &Path) -> Vec<(OsString, OsString)> {
    let mut env = vec![(OsString::from("PATH"), effective_path(runtime_program))];
    #[cfg(windows)]
    {
        env.push((OsString::from("USERPROFILE"), home.as_os_str().into()));
        env.push((OsString::from("APPDATA"), home.as_os_str().into()));
        for key in [
            "SystemRoot",
            "WINDIR",
            "ComSpec",
            "TEMP",
            "TMP",
            "ProgramFiles",
        ] {
            if let Some(value) = std::env::var_os(key) {
                env.push((OsString::from(key), value));
            }
        }
    }
    #[cfg(not(windows))]
    {
        env.push((OsString::from("HOME"), home.as_os_str().into()));
        env.push((
            OsString::from("XDG_CONFIG_HOME"),
            home.join("config").into_os_string(),
        ));
        env.push((
            OsString::from("XDG_DATA_HOME"),
            home.join("data").into_os_string(),
        ));
        for key in ["LANG", "LC_ALL", "TMPDIR", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
            if let Some(value) = std::env::var_os(key) {
                env.push((OsString::from(key), value));
            }
        }
    }
    if let Some(proxy) = crate::proxy::http_client::get_current_proxy_url() {
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            env.push((OsString::from(key), OsString::from(&proxy)));
        }
    }
    env
}

#[cfg(test)]
mod tests {
    use super::{
        materialize_provider_host, valid_package_source, EMBEDDED_PROVIDER_HOST,
        EMBEDDED_PROVIDER_MODULES,
    };

    #[test]
    fn prepared_host_contains_every_embedded_relative_import() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("runtime");
        let host = materialize_provider_host(&root).unwrap();
        assert_eq!(
            std::fs::read_to_string(&host).unwrap(),
            EMBEDDED_PROVIDER_HOST
        );
        for (filename, source) in EMBEDDED_PROVIDER_MODULES {
            let target = root.join(filename);
            assert_eq!(std::fs::read_to_string(&target).unwrap(), *source);
            std::fs::write(&target, "stale runtime module").unwrap();
        }
        materialize_provider_host(&root).unwrap();
        for (filename, source) in EMBEDDED_PROVIDER_MODULES {
            assert_eq!(
                std::fs::read_to_string(root.join(filename)).unwrap(),
                *source
            );
        }
    }

    #[test]
    fn package_source_requires_a_pinned_npm_version_or_absolute_path() {
        assert!(valid_package_source("@example/provider@1.2.3"));
        assert!(valid_package_source("open-code-provider@0.9.1"));
        let local_path = if cfg!(windows) {
            r"C:\provider-package"
        } else {
            "/Users/example/provider-package"
        };
        assert!(valid_package_source(local_path));
        assert!(!valid_package_source("@example/provider"));
        assert!(!valid_package_source("open-code-provider@^1.2.3"));
        assert!(!valid_package_source("https://example.test/provider.tgz"));
        assert!(!valid_package_source("../../provider"));
    }
}
