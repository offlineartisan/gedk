#!/usr/bin/env bash
# Installs Garden of Eden Development Kit (gedk) for the desktop session:
#   ~/.local/bin/gedk                                  launcher for this checkout's newest build
#   ~/.local/share/applications/codes.t3.Gedk.desktop  app launcher entry
#   ~/.local/share/icons/hicolor/scalable/apps/codes.t3.Gedk.svg
#
# The launcher starts the newer of target/debug/gedk and target/release/gedk,
# so a later cargo build is what Cmd/Super-Space opens.
#
# Usage: scripts/install-desktop.sh [--uninstall]
set -euo pipefail

app_id=codes.t3.Gedk
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
bin_link=$HOME/.local/bin/gedk
launcher=$data/applications/$app_id.desktop
icon=$data/icons/hicolor/scalable/apps/$app_id.svg

for arg in "$@"; do
  case $arg in
    --uninstall)
      rm -f "$launcher" "$icon"
      if [[ -L $bin_link || -f $bin_link ]]; then rm -f "$bin_link"; fi
      update-desktop-database -q "$data/applications" 2>/dev/null || true
      echo "Removed the Garden of Eden Development Kit launcher, icon, and ~/.local/bin link."
      exit 0
      ;;
    -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

debug_bin=$repo/target/debug/gedk
release_bin=$repo/target/release/gedk
if [[ ! -x $debug_bin && ! -x $release_bin ]]; then
  echo "Building $release_bin…"
  cargo build --release --manifest-path "$repo/Cargo.toml" -p gedk-workbench -p gedk-workbench-hot
fi

# Cargo can finish the host binary a moment after the hot-reload library.
# Workbench ignores a library older than the executable, so refresh the pair.
for profile in debug release; do
  exe=$repo/target/$profile/gedk
  lib=$repo/target/$profile/libgedk_workbench_hot.so
  if [[ -x $exe && -f $lib && $lib -ot $exe ]]; then
    touch "$lib"
  fi
done

mkdir -p "$(dirname "$bin_link")" "$(dirname "$launcher")" "$(dirname "$icon")"
if [[ -e $bin_link && ! -L $bin_link && ! -f $bin_link ]]; then
  echo "$bin_link exists and is not a launcher file; move it aside first." >&2
  exit 1
fi

# Replace a previous symlink or wrapper with a launcher that always execs the
# newest checkout build. exec keeps current_exe() on the real binary so
# hot-reload still finds libgedk_workbench_hot next to it.
rm -f "$bin_link"
cat >"$bin_link" <<EOF
#!/usr/bin/env bash
set -euo pipefail
repo=$(printf '%q' "$repo")
debug=\$repo/target/debug/gedk
release=\$repo/target/release/gedk
chosen=
if [[ -x \$debug && -x \$release ]]; then
  if [[ \$debug -nt \$release ]]; then
    chosen=\$debug
  else
    chosen=\$release
  fi
elif [[ -x \$debug ]]; then
  chosen=\$debug
elif [[ -x \$release ]]; then
  chosen=\$release
else
  echo "gedk: no build found in \$repo/target/{debug,release}" >&2
  exit 1
fi
exec "\$chosen" "\$@"
EOF
chmod 755 "$bin_link"
install -m 644 "$repo/assets/icon.svg" "$icon"

cat >"$launcher" <<EOF
[Desktop Entry]
Type=Application
Name=gedk
GenericName=Garden of Eden Development Kit
Comment=Garden of Eden Development Kit (GEDK) — standalone gedk Workbench
Exec=$bin_link
Path=$repo
Icon=$app_id
Terminal=false
Categories=Development;
Keywords=garden-of-eden;workbench;gedk-workbench;
StartupNotify=false
StartupWMClass=$app_id
EOF

update-desktop-database -q "$data/applications" 2>/dev/null || true
echo "Installed Garden of Eden Development Kit ($bin_link, $launcher)."
