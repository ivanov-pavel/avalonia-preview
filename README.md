# Avalonia Preview for Zed

Live preview of Avalonia `.axaml` files inside Zed. The extension renders the current XAML through the official Avalonia Designer protocol and saves the result as a PNG that is opened in a Zed image tab and automatically reloaded on every edit.

![Avalonia Preview in Zed](docs/preview.png)

## Features

- Renders the current editor text (including unsaved changes) with the real Avalonia designer host.
- Redraws on every change and updates the open PNG tab automatically.
- Uses a separate Rust language server that speaks the Avalonia remote designer protocol directly (`tcp-bson`, BSON messages); no custom C# helper is involved.
- Publishes XAML errors as Zed diagnostics and logs details to `%LOCALAPPDATA%\Zed\avalonia-preview\preview.log`.
- Builds the Avalonia project automatically when C# sources or project files changed.

## Requirements

- **Windows x86_64** (prebuilt language server is currently provided for this platform).
- [.NET SDK](https://dotnet.microsoft.com/) available as `dotnet` on `PATH`.
- An Avalonia project restored with NuGet so that `%USERPROFILE%\.nuget\packages\avalonia\<version>\tools\...\Avalonia.Designer.HostApp.dll` exists.
- Zed with the XML extension installed (the preview server attaches to the `XML` language; `.axaml`/`.xaml` are mapped to it via settings).

## Installation

The extension is not yet in the Zed extension registry; install it as a dev extension:

```sh
git clone https://github.com/ivanov-pavel/avalonia-preview.git
```

In Zed run `zed: install dev extension` and select the cloned directory. The Rust extension automatically downloads the matching `avalonia-preview-lsp-windows-x86_64.exe` from the latest GitHub Release into its work directory. Alternatively put `avalonia-preview-lsp.exe` into `PATH` to use a locally built binary.

Configure Zed (`settings.json`):

```jsonc
{
  "file_types": {
    "XML": ["axaml", "xaml"]
  }
}
```

Add a task to the global `tasks.json` (`zed: open tasks`):

```json
[
  {
    "label": "Avalonia Preview: Open",
    "command": "avalonia-preview-lsp.exe",
    "args": ["open", "$ZED_FILE"],
    "save": "current",
    "reveal": "never",
    "hide": "on_success",
    "show_summary": false,
    "show_command": false,
    "allow_concurrent_runs": false
  }
]
```

The `command` must point to the downloaded server or the server must be in `PATH`. After the extension downloads the server, it is located at
`%LOCALAPPDATA%\Zed\extensions\work\avalonia-preview\lsp\avalonia-preview-lsp-windows-x86_64.exe` (use the full path in `command`, for example `C:\\Users\\<you>\\AppData\\Local\\Zed\\extensions\\work\\avalonia-preview\\lsp\\avalonia-preview-lsp-windows-x86_64.exe`, or simply add that directory to `PATH`).

Optionally bind it in `keymap.json`:

```jsonc
{
  "context": "Editor",
  "use_key_equivalents": true,
  "bindings": {
    "ctrl-shift-alt-v": ["task::Spawn", { "task_name": "Avalonia Preview: Open" }]
  }
}
```

## Usage

1. Open your Avalonia project in Zed and trust the worktree when prompted.
2. Open any `.axaml` file.
3. Run **Avalonia Preview: Open** (or press `Ctrl+Shift+Alt+V` with the binding above).
4. The rendered preview opens as `%LOCALAPPDATA%\Zed\avalonia-preview\previews\<hash>\<FileName>.png` in a Zed tab.
5. Edit the XAML — the preview tab refreshes automatically.

Notes:

- Zed's image viewer has no scrollbars; it fits the image to the view on first open if it is larger than the pane. Click `100%` in the toolbar to view it at actual size.
- Non-Window roots (UserControl, Border, etc.) are wrapped in a sized preview Window (`800x600`, light background) with `x:Class` stripped.
- `<Styles>` and `<ResourceDictionary>` files render the content of `<Design.PreviewWith>` when present (with the file's styles/resources applied). If there is no `Design.PreviewWith`, a sample control gallery is shown as a fallback.
- Switching between already open XAML tabs without editing them does not trigger a redraw; edit or reopen the file (or run **Avalonia Preview: Open** again for that file).
- The rendered PNG is stored outside the project in `%LOCALAPPDATA%\Zed\avalonia-preview\previews\<hash>\<FileName>.png`, so the project tree stays clean and Zed watches the file for automatic reloads.

## Architecture

```
.
├── extension.toml, Cargo.toml, src/lib.rs   # Zed extension (Rust -> WASM)
└── lsp/                                      # Native Rust language server
    └── src/
        ├── main.rs      # LSP server + `open` / `render` CLI
        ├── designer.rs  # Avalonia remote designer protocol client (BSON/TCP)
        ├── bson.rs      # Minimal BSON encoder/decoder
        └── project.rs   # NuGet/project/build discovery, Zed CLI integration
```

The language server runs `dotnet exec Avalonia.Designer.HostApp.dll --transport tcp-bson://... --method avalonia-remote <app.dll>` (the official Avalonia designer host from the project's NuGet packages), sends `UpdateXamlMessage`, receives `FrameMessage` bitmaps, converts them to PNG and writes the preview file. Zed's image viewer watches the PNG file and reloads it automatically.

## Building from source

Extension (WASM target):

```sh
rustup target add wasm32-wasip2
cargo build --release --target wasm32-wasip2
```

Language server:

```sh
cd lsp
cargo build --release
# binary: lsp/target/release/avalonia-preview-lsp.exe
```

Run the server manually for debugging:

```sh
# Render XAML to a PNG file without opening Zed
avalonia-preview-lsp.exe render path\to\View.axaml preview.png

# Render and open the PNG in the existing Zed window
avalonia-preview-lsp.exe open path\to\View.axaml
```

## Limitations

- Windows x86_64 only for the prebuilt server.
- Requires an Avalonia project that can be built with `dotnet build` and has restored NuGet packages.
- Zed extensions cannot create custom in-editor panels; the preview is displayed in a regular Zed image tab.
- Preview rendering speed depends on Avalonia's runtime XAML compiler (typically under a second per change after the designer host has started).

## License

MIT — see [LICENSE](LICENSE).


