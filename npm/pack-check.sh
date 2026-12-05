#!/usr/bin/env bash
# Pack every npm package, then run the launcher against the local release binary.
# Usage: from anywhere, after `cargo build --release --locked`.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

os="$(uname -s)"
mach="$(uname -m)"
ext=""
case "$os" in
  Linux)
    case "$mach" in
      x86_64) id=linux-x64 ;;
      aarch64|arm64) id=linux-arm64 ;;
      *) echo "unsupported linux $mach"; exit 1 ;;
    esac
    ;;
  Darwin)
    case "$mach" in
      x86_64) id=darwin-x64 ;;
      arm64) id=darwin-arm64 ;;
      *) echo "unsupported darwin $mach"; exit 1 ;;
    esac
    ;;
  MINGW*|MSYS*|CYGWIN*)
    id=windows-x64
    ext=".exe"
    ;;
  *)
    echo "unsupported $os $mach"
    exit 1
    ;;
esac

ver="$(grep -m 1 '^version = ' Cargo.toml | cut -d '"' -f 2)"
export VER="$ver"

node -e '
const fs = require("fs");
const server = JSON.parse(fs.readFileSync("server.json", "utf8"));
const pkg = JSON.parse(fs.readFileSync("npm/mem-harness/package.json", "utf8"));
if (server.$schema !== "https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json") {
  throw new Error("server.json schema");
}
if (server.description.length < 1 || server.description.length > 100) {
  throw new Error("description length " + server.description.length);
}
if (server.name !== "io.github.IronAdamant/mem-harness") throw new Error("server name");
if (pkg.mcpName !== server.name) throw new Error("mcpName");
if (pkg.bin["mem-harness"] !== "bin/mem-harness.js") throw new Error("bin");
if (pkg.dependencies && Object.keys(pkg.dependencies).length) throw new Error("dependencies");
const optional = Object.keys(pkg.optionalDependencies || {}).sort();
const expect = [
  "@iron_adamant/mem-harness-darwin-arm64",
  "@iron_adamant/mem-harness-darwin-x64",
  "@iron_adamant/mem-harness-linux-arm64",
  "@iron_adamant/mem-harness-linux-x64",
  "@iron_adamant/mem-harness-windows-x64",
];
if (optional.join("\n") !== expect.join("\n")) throw new Error("optionalDependencies");
const ver = process.env.VER;
for (const name of expect) {
  const dir = "npm/" + name.split("/")[1];
  const plat = JSON.parse(fs.readFileSync(dir + "/package.json", "utf8"));
  if (plat.name !== name) throw new Error(dir + " name");
  if (plat.version !== ver) throw new Error(dir + " version");
  if (pkg.optionalDependencies[name] !== ver) throw new Error(name + " pin");
}
const entry = server.packages && server.packages[0];
if (!entry || entry.registryType !== "npm") throw new Error("registryType");
if (entry.identifier !== "@iron_adamant/mem-harness") throw new Error("identifier");
if (!entry.transport || entry.transport.type !== "stdio") throw new Error("transport");
const args = entry.packageArguments || [];
if (args.length !== 1 || args[0].type !== "positional" || args[0].value !== "mcp") {
  throw new Error("mcp arg");
}
if (entry.version !== ver || pkg.version !== ver || server.version !== ver) {
  throw new Error("version");
}
'

stage="$(mktemp -d)"
out="$(mktemp -d)"
work="$(mktemp -d)"
cleanup() { rm -rf "$stage" "$out" "$work"; }
trap cleanup EXIT

cp -a "$root/npm/." "$stage/"
pkg="mem-harness-${id}"
src="target/release/mem-harness${ext}"
if [ ! -f "$src" ]; then
  echo "missing $src. Run: cargo build --release --locked"
  exit 1
fi
cp "$src" "$stage/$pkg/mem-harness${ext}"
if [ -z "$ext" ]; then
  chmod +x "$stage/$pkg/mem-harness"
fi

shopt -s nullglob
dirs=("$stage"/mem-harness "$stage"/mem-harness-*)
if [ "${#dirs[@]}" -ne 6 ]; then
  echo "expected 6 npm packages, found ${#dirs[@]}"
  exit 1
fi
for dir in "${dirs[@]}"; do
  npm pack --quiet --pack-destination "$out" "$dir" >/dev/null
done

main_tgz="$out/iron_adamant-mem-harness-${ver}.tgz"
plat_tgz="$out/iron_adamant-${pkg}-${ver}.tgz"
test -f "$main_tgz"
test -f "$plat_tgz"
main_list="$(tar -tzf "$main_tgz")"
plat_list="$(tar -tzf "$plat_tgz")"
[[ "$main_list" == *"package/bin/mem-harness.js"* ]]
[[ "$main_list" == *"package/bin/launch.js"* ]]
[[ "$plat_list" == *"package/mem-harness${ext}"* ]]

# Lay out the two packages as npm does under node_modules in $1.
unpack() {
  local base="$1/node_modules/@iron_adamant"
  mkdir -p "$base"
  tar -xzf "$main_tgz" -C "$base"
  mv "$base/package" "$base/mem-harness"
  tar -xzf "$plat_tgz" -C "$base"
  mv "$base/package" "$base/$pkg"
}

# The harness keeps stores under the home folder. Run it with a throwaway
# home and project, so the check writes nothing of the user's.
home="$work/home"
proj="$work/project"
mkdir -p "$home" "$proj"
if [ -n "$ext" ] && command -v cygpath >/dev/null 2>&1; then
  # A Windows program needs a drive in its home folder; /tmp/x has none.
  home="$(cygpath -w "$home")"
fi
run() {
  (cd "$proj" && HOME="$home" USERPROFILE="$home" MEM_HARNESS_CONFIG= MEM_HARNESS_PROJECT= "$@")
}

unpack "$work/global"
launcher="$work/global/node_modules/@iron_adamant/mem-harness/bin/mem-harness.js"
[[ "$(run node "$launcher" --version)" == "mem-harness ${ver}" ]]
[[ "$(run node "$launcher" --help)" == *"one MCP server and one set of hooks"* ]]

req='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"ci","version":"0"}}}'
resp="$(printf '%s\n' "$req" | run node "$launcher" mcp 2>/dev/null)"
[[ "$resp" == *'"name":"mem-harness"'* ]]
[[ "$resp" == *"\"version\":\"${ver}\""* ]]

# install, run through the Node launcher, prints the platform package's
# native binary (no Node in the hook path) and no warning.
stdout="$(run node "$launcher" install 2>"$work/err")"
mcp_line="$(printf '%s\n' "$stdout" | grep '^claude mcp add')"
[[ "$mcp_line" == *"${pkg}"*"mem-harness${ext}' mcp" ]]
[[ "$mcp_line" != *".js"* ]]
if grep -q warning "$work/err"; then
  echo "install warned outside a runner cache:"; cat "$work/err"; exit 1
fi

# From an npx cache it warns and names npm install -g.
unpack "$work/npm-cache/_npx/0123abcd"
npx_launcher="$work/npm-cache/_npx/0123abcd/node_modules/@iron_adamant/mem-harness/bin/mem-harness.js"
run node "$npx_launcher" install >/dev/null 2>"$work/err"
grep -q "npm install -g @iron_adamant/mem-harness" "$work/err"

echo "npm pack ok ($pkg)"
