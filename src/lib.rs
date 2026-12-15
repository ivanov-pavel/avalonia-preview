use zed_extension_api as zed;

const REPOSITORY: &str = "ivanov-pavel/avalonia-preview";
const BINARY_PATH: &str = "lsp/avalonia-preview-lsp-windows-x86_64.exe";
const VERSION_PATH: &str = "lsp/version.txt";

struct AvaloniaPreviewExtension;

impl zed::Extension for AvaloniaPreviewExtension {
    fn new() -> Self {
        Self
    }

    fn language_server_command(
        &mut self,
        _language_server_id: &zed::LanguageServerId,
        worktree: &zed::Worktree,
    ) -> zed::Result<zed::Command> {
        // Allow using a locally installed binary from PATH (useful for development).
        if let Some(command) = worktree
            .which("avalonia-preview-lsp.exe")
            .or_else(|| worktree.which("avalonia-preview-lsp"))
        {
            return Ok(zed::Command {
                command,
                args: vec![],
                env: vec![],
            });
        }

        let (os, arch) = zed::current_platform();
        match (os, arch) {
            (zed::Os::Windows, zed::Architecture::X8664) => {}
            _ => {
                return Err(
                    "Avalonia Preview currently provides a prebuilt language server only for \
                     Windows x86_64. Install avalonia-preview-lsp into PATH for other platforms."
                        .to_string(),
                )
            }
        }

        let asset_name = "avalonia-preview-lsp-windows-x86_64.exe";
        let release = zed::latest_github_release(
            REPOSITORY,
            zed::GithubReleaseOptions {
                require_assets: true,
                pre_release: false,
            },
        )?;
        let asset = release
            .assets
            .iter()
            .find(|asset| asset.name == asset_name)
            .ok_or_else(|| {
                format!(
                    "Release {} of {REPOSITORY} does not contain {asset_name}",
                    release.version
                )
            })?;

        let installed_version = std::fs::read_to_string(VERSION_PATH).unwrap_or_default();
        if installed_version.trim() != release.version || !std::path::Path::new(BINARY_PATH).is_file()
        {
            if let Some(parent) = std::path::Path::new(BINARY_PATH).parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
            }
            zed::download_file(
                &asset.download_url,
                BINARY_PATH,
                zed::DownloadedFileType::Uncompressed,
            )?;
            zed::make_file_executable(BINARY_PATH)?;
            let _ = std::fs::write(VERSION_PATH, &release.version);
        }

        let command = std::fs::canonicalize(BINARY_PATH)
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_else(|_| BINARY_PATH.to_string());

        Ok(zed::Command {
            command,
            args: vec![],
            env: vec![],
        })
    }
}

zed::register_extension!(AvaloniaPreviewExtension);
