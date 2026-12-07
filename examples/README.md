# Examples

They need `opcp`: from `rust/`, `cargo install --path crates/opcp-cli` installs it in `~/.cargo/bin`. The scripts look for it in `$OPCP`, then in `PATH`, then in `~/.cargo/bin` and `~/.local/bin`, because the session of the desktop may not have those in its `PATH`. They also need `kdialog`, and the clipboard script `wl-paste` (wl-clipboard). They show a notification only when sending fails.

## «Send to» in Dolphin
A service menu that lists, with `opcp programs`, the programs and targets that accept all the files and folders selected, shows them with `kdialog --menu`, sends them with `opcp send` and reports the result with `kdialog --passivepopup`. Files go by path: a program that has not adopted OPCP is launched with them through its desktop entry, as with «Open with».

```sh
install -Dm755 dolphin/opcp-send-to ~/.local/bin/opcp-send-to
mkdir -p ~/.local/share/kio/servicemenus
sed "s|^Exec=opcp-send-to|Exec=$HOME/.local/bin/opcp-send-to|" dolphin/opcp-send-to.desktop > ~/.local/share/kio/servicemenus/opcp-send-to.desktop
chmod +x ~/.local/share/kio/servicemenus/opcp-send-to.desktop
```

`Exec` must have the absolute path of the script, as the `sed` above writes it: Dolphin does not find it in `~/.local/bin` when the session does not have it in its `PATH`. On KDE Frameworks 6 the service menu must be executable. Right-click a file or folder in Dolphin: «Send to…» is in the menu, or under «Actions».

## Sending the clipboard
`clipboard/opcp-send-clipboard` sends what is copied: copied files as files, links as a list of links, and otherwise an image or text, choosing the type with `wl-paste --list-types`. It lists with `opcp programs --save` and sends with `opcp send --save`, so that an image or text that is only in memory can go to a program that has not adopted OPCP: it is saved to a new file in the download directory (`XDG_DOWNLOAD_DIR`, or `$HOME`), which stays there.

```sh
install -Dm755 clipboard/opcp-send-clipboard ~/.local/bin/opcp-send-clipboard
```

Bind it to a shortcut in System Settings › Keyboard › Shortcuts › Add New › Command or Script, with the absolute path of the script.

## A program that has adopted OPCP
`manifests/org.example.Notes.json` declares a program that accepts images and text, and `applications/org.example.Notes.desktop` is its entry in the native registry, with `NoDisplay=true` so that it is not in the application menu. Install both, the entry with the absolute path of `opcp` in `Exec`, as the `sed` below writes it (Konsole, launched from Dolphin, does not find `opcp` when the session does not have `~/.cargo/bin` in its `PATH`), and run a listener that prints what it receives:

```sh
install -Dm644 manifests/org.example.Notes.json ~/.local/share/opcp/manifests/org.example.Notes.json
mkdir -p ~/.local/share/applications
sed "s| opcp listen | $HOME/.cargo/bin/opcp listen |" applications/org.example.Notes.desktop > ~/.local/share/applications/org.example.Notes.desktop
opcp listen org.example.Notes --accept 'image/*' --accept 'text/*' --target board=Board
```

While it runs, «Notes (OPCP example)» and its target «Board» appear in the menus for images and text, and what is sent to them is printed in its terminal. When it is not running, choosing it launches it through its desktop entry, a Konsole window that runs the same listener; edit `Exec` to use another terminal, or another path of `opcp`.
