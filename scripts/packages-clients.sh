#!/usr/bin/env bash
# Round trips of the real package clients against the built server (E23.5 to E23.12): publish with the client
# of each format and install what was published with the client again. Opt-in: it is not part of the normal test
# suite (the protocol tests in crates/cove-transport/tests/packages_formats do that), and every client that is
# missing is skipped. Clients that are not installed run from their official images when docker works
# (python/twine/pip, maven, composer, helm, debian, alpine, fedora); set PACKAGES_CLIENTS_NO_DOCKER=1 to skip
# those. Server code starts no programs; this script is the only place that does.
#
# Usage: scripts/packages-clients.sh [path/to/ferabido-cove]      (default: target/debug/ferabido-cove)
#        CLIENTS="npm cargo" scripts/packages-clients.sh      (run only these)
# Result: one line per client (PASS, SKIP or FAIL), exit status 1 when one failed.
set -uo pipefail

cd "$(dirname "$0")/.."
bin="${1:-target/debug/ferabido-cove}"
[ -x "$bin" ] || cargo build -p ferabido-cove
bin="$(realpath "$bin")"
ALL="npm cargo pypi maven nuget go composer helm debian alpine rpm conan conda rubygems arch"
CLIENTS="${CLIENTS:-$ALL}"

work="$(mktemp -d)"
server_pid=""
cleanup() {
    [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null && wait "$server_pid" 2>/dev/null || true
    chmod -R u+w "$work" 2>/dev/null || true
    if [ -n "${KEEP_WORK:-}" ]; then echo "work directory kept: $work"; else rm -rf "$work"; fi
}
trap cleanup EXIT

# Clients keep their configuration and caches in the temporary directory, not in the home directory.
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
# `go` may be a mise shim without a version set: then the newest installed version is run through mise.
GO_MISE_VERSION=""
if ! go version >/dev/null 2>&1 && command -v mise >/dev/null 2>&1; then
    GO_MISE_VERSION="$(ls "$HOME/.local/share/mise/installs/go" 2>/dev/null | sort -V | tail -n 1 || true)"
fi
export HOME="$work/home"
export XDG_CONFIG_HOME="$HOME/.config" XDG_CACHE_HOME="$HOME/.cache"
mkdir -p "$HOME"

export COVE_SSH_LISTEN=127.0.0.1:0
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
URL="http://127.0.0.1:$port"
HOSTPORT="127.0.0.1:$port"
COVE_DATA_DIR="$work/data" COVE_HTTP_LISTEN="127.0.0.1:$port" COVE_BASE_URL="$URL" \
    COVE_BOOTSTRAP_ADMIN_NAME=admin COVE_BOOTSTRAP_ADMIN_EMAIL=admin@example.org \
    COVE_BOOTSTRAP_TOKEN_FILE="$work/token" \
    "$bin" >"$work/server.log" 2>&1 &
server_pid=$!
for _ in $(seq 1 150); do
    if [ -s "$work/token" ] && curl -fsS "$URL/healthz" >/dev/null 2>&1; then break; fi
    kill -0 "$server_pid" 2>/dev/null || { echo "the server exited:" >&2; cat "$work/server.log" >&2; exit 1; }
    sleep 0.2
done
[ -s "$work/token" ] || { echo "the server did not become ready" >&2; exit 1; }
TOKEN="$(cat "$work/token")"
REG="$URL/api/packages/admin"
AUTHED="http://admin:$TOKEN@$HOSTPORT/api/packages/admin"

have() { command -v "$1" >/dev/null 2>&1; }
docker_ok() { [ -z "${PACKAGES_CLIENTS_NO_DOCKER:-}" ] && have docker && docker info >/dev/null 2>&1; }
# docker run with the host network, the work directory of the client and the user of the caller.
drun() {
    local image="$1"; shift
    docker run --rm --network host --entrypoint "" --user "$(id -u):$(id -g)" -e HOME=/tmp/home -v "$work:/work" "$image" "$@"
}
gocmd() {
    if [ -n "$GO_MISE_VERSION" ]; then mise x "go@$GO_MISE_VERSION" -- go "$@"; else go "$@"; fi
}
go_ok() { [ -z "$GO_MISE_VERSION" ] && go version >/dev/null 2>&1 || [ -n "$GO_MISE_VERSION" ]; }

pass=(); skip=(); fail=()
run_client() {
    local name="$1"
    case " $CLIENTS " in *" $name "*) ;; *) return ;; esac
    echo "== $name"
    local out="$work/$name.log"
    set +e
    ( set -eo pipefail; "client_$name" ) >"$out" 2>&1
    local rc=$?
    set -e
    if [ $rc -eq 0 ]; then pass+=("$name"); echo "PASS $name"
    elif [ $rc -eq 77 ]; then skip+=("$name"); echo "SKIP $name: $(tail -n 1 "$out")"
    else fail+=("$name"); echo "FAIL $name"; tail -n 40 "$out"; fi
    set -u
}
skip_unless() { "$@" || { echo "client not available"; exit 77; }; }

# ---------------------------------------------------------------------------------------------------------
client_npm() {
    skip_unless have npm
    local d="$work/npm"; mkdir -p "$d/pub" "$d/use"
    cat >"$d/npmrc" <<RC
registry=$REG/npm/
@admin:registry=$REG/npm/
//$HOSTPORT/api/packages/admin/npm/:_authToken=$TOKEN
cache=$d/cache
RC
    for name in "@admin/clientdemo" "plaindemo"; do
        local dir="$d/pub/$(basename "$name")"; mkdir -p "$dir"
        printf '{"name":"%s","version":"1.0.0","description":"round trip","main":"index.js"}\n' "$name" >"$dir/package.json"
        echo "module.exports = 'npm-ok';" >"$dir/index.js"
        (cd "$dir" && npm publish --userconfig "$d/npmrc")
    done
    (cd "$d/use" && echo '{"name":"consumer","version":"1.0.0"}' >package.json &&
        npm install @admin/clientdemo plaindemo --userconfig "$d/npmrc" &&
        [ "$(node -e "console.log(require('@admin/clientdemo'))")" = "npm-ok" ] &&
        npm view @admin/clientdemo version --userconfig "$d/npmrc" | grep -q '^1.0.0$' &&
        npm dist-tag add plaindemo@1.0.0 beta --userconfig "$d/npmrc" &&
        npm dist-tag ls plaindemo --userconfig "$d/npmrc" | grep -q '^beta: 1.0.0$')
    # A version is published once: the second publish is refused with 409.
    again="$(cd "$d/pub/plaindemo" && npm publish --userconfig "$d/npmrc" 2>&1 || true)"
    grep -qiE "cannot publish over|409" <<<"$again"
    (cd "$d/pub/plaindemo" && npm unpublish plaindemo@1.0.0 --force --userconfig "$d/npmrc")
}

client_cargo() {
    skip_unless have cargo
    local d="$work/cargo"; mkdir -p "$d"
    export CARGO_HOME="$d/home" CARGO_REGISTRIES_COVE_TOKEN="$TOKEN"
    export CARGO_REGISTRIES_COVE_INDEX="sparse+$REG/cargo/"
    mkdir -p "$d/lib/src"
    cat >"$d/lib/Cargo.toml" <<'T'
[package]
name = "clientdemo"
version = "0.1.0"
edition = "2021"
description = "round trip"
license = "MIT"
T
    echo 'pub fn hello() -> &'"'"'static str { "cargo-ok" }' >"$d/lib/src/lib.rs"
    (cd "$d/lib" && cargo publish --registry cove --allow-dirty)
    mkdir -p "$d/use/src"
    cat >"$d/use/Cargo.toml" <<'T'
[package]
name = "consumer"
version = "0.1.0"
edition = "2021"
[dependencies]
clientdemo = { version = "0.1", registry = "cove" }
T
    echo 'fn main() { println!("{}", clientdemo::hello()); }' >"$d/use/src/main.rs"
    (cd "$d/use" && [ "$(cargo run -q)" = "cargo-ok" ])
    (cd "$d/lib" && cargo yank --registry cove --version 0.1.0 clientdemo &&
        curl -fsS "$REG/cargo/cl/ie/clientdemo" | grep -q '"yanked":true' &&
        cargo yank --registry cove --version 0.1.0 --undo clientdemo &&
        curl -fsS "$REG/cargo/cl/ie/clientdemo" | grep -q '"yanked":false')
    (cd "$d/use" && cargo search --registry cove clientdemo | grep -q clientdemo)
}

client_pypi() {
    skip_unless docker_ok
    local d="$work/pypi"; mkdir -p "$d/pkg/demo_pkg"
    cat >"$d/pkg/pyproject.toml" <<'T'
[build-system]
requires = ["setuptools>=61"]
build-backend = "setuptools.build_meta"
[project]
name = "Demo_Pkg"
version = "1.0.0"
description = "round trip"
requires-python = ">=3.8"
T
    echo 'VALUE = "pypi-ok"' >"$d/pkg/demo_pkg/__init__.py"
    drun python:3-slim sh -ec "
        pip install -q --no-cache-dir --no-warn-script-location build twine
        cd /work/pypi/pkg && python -m build -q
        python -m twine upload --non-interactive --repository-url $URL/api/packages/admin/pypi -u admin -p $TOKEN dist/*
        if python -m twine upload --non-interactive --repository-url $URL/api/packages/admin/pypi -u admin -p $TOKEN dist/* 2>/dev/null; then echo 'second upload accepted'; exit 1; fi
        python -m venv /tmp/v && /tmp/v/bin/pip install -q --no-cache-dir --index-url $AUTHED/pypi/simple/ --trusted-host 127.0.0.1 demo-pkg
        /tmp/v/bin/python -c 'import demo_pkg; assert demo_pkg.VALUE == \"pypi-ok\"'
    "
}

client_maven() {
    skip_unless docker_ok
    local d="$work/maven"; mkdir -p "$d/pub/src/main/java/demo" "$d/use" "$d/m2"
    cat >"$d/settings.xml" <<S
<settings><servers><server><id>cove</id><username>admin</username><password>$TOKEN</password></server></servers>
<mirrors><mirror><id>cove-http</id><mirrorOf>external:http:*</mirrorOf><url>$REG/maven</url><blocked>false</blocked></mirror></mirrors></settings>
S
    # The mirror above would catch every http repository; the build uses the repository below directly.
    cat >"$d/settings.xml" <<S
<settings><servers><server><id>cove</id><username>admin</username><password>$TOKEN</password></server></servers></settings>
S
    cat >"$d/pub/pom.xml" <<P
<project xmlns="http://maven.apache.org/POM/4.0.0"><modelVersion>4.0.0</modelVersion>
<groupId>org.example</groupId><artifactId>clientdemo</artifactId><version>1.0</version><name>Client Demo</name>
<properties><maven.compiler.source>17</maven.compiler.source><maven.compiler.target>17</maven.compiler.target></properties>
<distributionManagement><repository><id>cove</id><url>$REG/maven</url></repository>
<snapshotRepository><id>cove</id><url>$REG/maven</url></snapshotRepository></distributionManagement></project>
P
    echo 'package demo; public class Hello { public static String hi() { return "maven-ok"; } }' >"$d/pub/src/main/java/demo/Hello.java"
    cat >"$d/use/pom.xml" <<P
<project xmlns="http://maven.apache.org/POM/4.0.0"><modelVersion>4.0.0</modelVersion>
<groupId>org.example</groupId><artifactId>consumer</artifactId><version>1.0</version>
<repositories><repository><id>cove</id><url>$REG/maven</url><snapshots><enabled>true</enabled></snapshots></repository></repositories>
<dependencies><dependency><groupId>org.example</groupId><artifactId>clientdemo</artifactId><version>1.0</version></dependency></dependencies></project>
P
    mkdir -p "$d/use-snapshot"
    sed 's#<version>1.0</version></dependency>#<version>2.0-SNAPSHOT</version></dependency>#' "$d/use/pom.xml" >"$d/use-snapshot/pom.xml"
    drun maven:3-eclipse-temurin-21 sh -ec "
        export MAVEN_ARGS=-Dmaven.repo.local=/work/maven/m2 MAVEN_CONFIG=/tmp/mvn
        cd /work/maven/pub && mvn -q -B -s /work/maven/settings.xml deploy
        sed -i 's#<version>1.0</version><name>#<version>2.0-SNAPSHOT</version><name>#' pom.xml
        mvn -q -B -s /work/maven/settings.xml deploy
        rm -rf /work/maven/m2/org
        cd /work/maven/use && mvn -q -B -s /work/maven/settings.xml dependency:resolve
        test -f /work/maven/m2/org/example/clientdemo/1.0/clientdemo-1.0.jar
        cd /work/maven/use-snapshot && mvn -q -B -s /work/maven/settings.xml dependency:resolve
        ls /work/maven/m2/org/example/clientdemo/2.0-SNAPSHOT/*.jar
    "
    curl -fsS "$REG/maven/org/example/clientdemo/maven-metadata.xml" | grep -q '<version>1.0</version>'
}

client_nuget() {
    skip_unless have dotnet
    local d="$work/nuget"; mkdir -p "$d/use"
    local tfm; tfm="net$(dotnet --version | cut -d. -f1).0"
    python3 - "$d" "$tfm" <<'PY'
import sys, zipfile
d, tfm = sys.argv[1], sys.argv[2]
nuspec = f"""<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2013/05/nuspec.xsd"><metadata>
<id>Client.Demo</id><version>1.0.0</version><authors>admin</authors><description>round trip</description>
<dependencies><group targetFramework="{tfm}" /></dependencies></metadata></package>"""
with zipfile.ZipFile(d + "/Client.Demo.1.0.0.nupkg", "w", zipfile.ZIP_DEFLATED) as z:
    z.writestr("[Content_Types].xml", '<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="nuspec" ContentType="application/octet"/><Default Extension="dll" ContentType="application/octet"/></Types>')
    z.writestr("_rels/.rels", '<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Type="http://schemas.microsoft.com/packaging/2010/07/manifest" Target="/Client.Demo.nuspec" Id="R1"/></Relationships>')
    z.writestr("Client.Demo.nuspec", nuspec)
    z.writestr(f"lib/{tfm}/Client.Demo.dll", b"MZ-dummy")
PY
    dotnet nuget push "$d/Client.Demo.1.0.0.nupkg" --source "$REG/nuget/index.json" --api-key "$TOKEN" --allow-insecure-connections
    ! dotnet nuget push "$d/Client.Demo.1.0.0.nupkg" --source "$REG/nuget/index.json" --api-key "$TOKEN" --allow-insecure-connections --skip-duplicate=false >/dev/null 2>&1
    cat >"$d/use/nuget.config" <<N
<configuration><packageSources><clear /><add key="cove" value="$REG/nuget/index.json" allowInsecureConnections="true" /></packageSources></configuration>
N
    cat >"$d/use/use.csproj" <<C
<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>$tfm</TargetFramework><DisableTransitiveFrameworkReferenceDownloads>true</DisableTransitiveFrameworkReferenceDownloads></PropertyGroup>
<ItemGroup><PackageReference Include="Client.Demo" Version="1.0.0" /></ItemGroup></Project>
C
    (cd "$d/use" && DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 dotnet restore --packages "$d/packages" use.csproj)
    test -f "$d/packages/client.demo/1.0.0/client.demo.1.0.0.nupkg"
    dotnet nuget list source --configfile "$d/use/nuget.config" >/dev/null
    curl -fsS "$REG/nuget/query?q=client" | grep -q '"Client.Demo"'
}

client_go() {
    skip_unless go_ok
    local d="$work/go"; mkdir -p "$d/use"
    python3 - "$d" <<'PY'
import sys, zipfile
d = sys.argv[1]
m = "example.com/clientdemo@v1.0.0"
with zipfile.ZipFile(d + "/mod.zip", "w", zipfile.ZIP_DEFLATED) as z:
    z.writestr(m + "/go.mod", "module example.com/clientdemo\n\ngo 1.21\n")
    z.writestr(m + "/demo.go", 'package clientdemo\n\nfunc Hello() string { return "go-ok" }\n')
PY
    curl -fsS --user "admin:$TOKEN" --upload-file "$d/mod.zip" "$REG/go/upload"
    cat >"$d/use/main.go" <<'G'
package main

import (
	"fmt"

	"example.com/clientdemo"
)

func main() { fmt.Println(clientdemo.Hello()) }
G
    (cd "$d/use" &&
        export GOPATH="$d/gopath" GOFLAGS=-mod=mod GOPROXY="$REG/go" GONOSUMDB='*' GOSUMDB=off GONOSUMCHECK=1 GOINSECURE='example.com/*' &&
        gocmd mod init consumer &&
        gocmd get example.com/clientdemo@v1.0.0 &&
        [ "$(gocmd run .)" = "go-ok" ] &&
        versions="$(gocmd list -m -versions example.com/clientdemo)" && echo "versions: [$versions]" &&
        [ "$versions" = "example.com/clientdemo v1.0.0" ] &&
        { gocmd get example.com/clientdemo@latest; echo "get latest rc=$?"; })
}

client_composer() {
    skip_unless docker_ok
    local d="$work/composer"; mkdir -p "$d/use" "$d/pkg/tool-1/src"
    echo '{"name":"admin/tool","description":"round trip","type":"library","autoload":{"psr-4":{"Tool\\":"src/"}}}' >"$d/pkg/tool-1/composer.json"
    echo '<?php namespace Tool; class Hello { const V = "composer-ok"; }' >"$d/pkg/tool-1/src/Hello.php"
    (cd "$d/pkg" && zip -qr ../tool.zip tool-1)
    curl -fsS --user "admin:$TOKEN" -X PUT --upload-file "$d/tool.zip" "$REG/composer?version=1.0.0"
    cat >"$d/use/composer.json" <<C
{"name":"admin/consumer","repositories":[{"type":"composer","url":"$REG/composer"}],"require":{"admin/tool":"1.0.0"},"config":{"secure-http":false}}
C
    echo "{\"http-basic\":{\"127.0.0.1\":{\"username\":\"admin\",\"password\":\"$TOKEN\"}}}" >"$d/use/auth.json"
    drun composer:2 sh -ec "
        export COMPOSER_HOME=/tmp/composer
        cd /work/composer/use && composer install --no-interaction --no-progress
        php -r 'require \"vendor/autoload.php\"; echo Tool\\Hello::V;' | grep -q composer-ok
    "
}

client_helm() {
    skip_unless docker_ok
    local d="$work/helm"; mkdir -p "$d"
    drun alpine/helm:latest sh -ec "
        cd /work/helm && helm create demo >/dev/null && sed -i 's/^version:.*/version: 0.2.0/' demo/Chart.yaml && helm package demo
    "
    curl -fsS --user "admin:$TOKEN" -F "chart=@$d/demo-0.2.0.tgz" "$REG/helm/api/charts"
    [ "$(curl -s -o /dev/null -w '%{http_code}' --user "admin:$TOKEN" -F "chart=@$d/demo-0.2.0.tgz" "$REG/helm/api/charts")" = 409 ]
    drun alpine/helm:latest sh -ec "
        mkdir -p /work/helm/out && cd /work/helm/out
        helm repo add cove $REG/helm --username admin --password $TOKEN
        helm repo update
        helm search repo cove/demo | grep -q 0.2.0
        helm pull cove/demo --version 0.2.0
        test -f demo-0.2.0.tgz
    "
}

# Root containers that write nothing to the work directory: package building and installation as root.
rrun() { local image="$1"; shift; docker run --rm --network host --entrypoint "" "$image" "$@"; }

client_debian() {
    skip_unless docker_ok
    rrun debian:bookworm-slim sh -ec "
        apt-get update -qq && apt-get install -y -qq --no-install-recommends curl ca-certificates >/dev/null
        mkdir -p /b/hello/DEBIAN /b/hello/usr/bin
        printf '#!/bin/sh\necho deb-ok\n' >/b/hello/usr/bin/hello-deb && chmod 755 /b/hello/usr/bin/hello-deb
        printf 'Package: hello-deb\nVersion: 1.0-1\nArchitecture: all\nMaintainer: Admin <admin@example.org>\nDescription: round trip\n' >/b/hello/DEBIAN/control
        dpkg-deb --root-owner-group --build /b/hello /b/hello-deb_1.0-1_all.deb
        curl -fsS --user admin:$TOKEN -T /b/hello-deb_1.0-1_all.deb $REG/debian/pool/bookworm/main/upload
        test \$(curl -s -o /dev/null -w '%{http_code}' --user admin:$TOKEN -T /b/hello-deb_1.0-1_all.deb $REG/debian/pool/bookworm/main/upload) = 409
        echo 'deb [trusted=yes] $REG/debian bookworm main' >/etc/apt/sources.list.d/cove.list
        apt-get update -qq
        apt-get install -y -qq hello-deb >/dev/null
        test \"\$(hello-deb)\" = deb-ok
        apt-cache policy hello-deb | grep -q 1.0-1
    "
}

client_alpine() {
    skip_unless docker_ok
    local d="$work/alpine"; mkdir -p "$d"
    python3 - "$d" <<'PY'
import gzip, hashlib, io, sys, tarfile, time
d = sys.argv[1]
def tar_bytes(files, strip_end):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.GNU_FORMAT) as tf:
        for name, data, mode in files:
            info = tarfile.TarInfo(name); info.mode = mode; info.mtime = 1700000000
            info.uname = info.gname = "root"
            if data is None:
                info.type = tarfile.DIRTYPE
                tf.addfile(info)
            else:
                info.size = len(data)
                tf.addfile(info, io.BytesIO(data))
    raw = buf.getvalue()
    if strip_end:
        raw = raw.rstrip(b"\0"); raw += b"\0" * (-len(raw) % 512)
    else:
        raw = raw.rstrip(b"\0"); raw += b"\0" * (-len(raw) % 512) + b"\0" * 1024
    out = io.BytesIO()
    with gzip.GzipFile(fileobj=out, mode="wb", mtime=0) as g: g.write(raw)
    return out.getvalue()
data = tar_bytes([("usr", None, 0o755), ("usr/bin", None, 0o755), ("usr/bin/hello-apk", b"#!/bin/sh\necho apk-ok\n", 0o755)], False)
datahash = hashlib.sha256(data).hexdigest()
info = f"""pkgname = hello-apk
pkgver = 1.0-r0
pkgdesc = round trip
url = https://example.com
builddate = {int(time.time())}
packager = admin
size = 24
datahash = {datahash}
arch = x86_64
origin = hello-apk
license = MIT
""".encode()
control = tar_bytes([(".PKGINFO", info, 0o644)], True)
open(d + "/hello-apk-1.0-r0.apk", "wb").write(control + data)
PY
    curl -fsS --user "admin:$TOKEN" -T "$d/hello-apk-1.0-r0.apk" "$REG/alpine/v3.20/main"
    [ "$(curl -s -o /dev/null -w '%{http_code}' --user "admin:$TOKEN" -T "$d/hello-apk-1.0-r0.apk" "$REG/alpine/v3.20/main")" = 409 ]
    docker run --rm --network host --entrypoint "" alpine:3.20 sh -ec "
        apk --no-scripts --allow-untrusted --no-cache --repositories-file /dev/null -X $REG/alpine/v3.20/main add hello-apk || echo apk-warned-about-hand-built-package
        test \"\$(hello-apk)\" = apk-ok
    "
}

client_rpm() {
    skip_unless docker_ok
    rrun fedora:latest sh -ec "
        dnf -y -q install rpm-build >/dev/null
        mkdir -p /root/rpmbuild/SPECS /root/rpmbuild/SOURCES
        cat >/root/rpmbuild/SPECS/hello-rpm.spec <<'SPEC'
Name: hello-rpm
Version: 1.0
Release: 1
Summary: round trip
License: MIT
BuildArch: noarch
%description
Round trip of the rpm registry.
%install
mkdir -p %{buildroot}/usr/bin
printf '#!/bin/sh\\necho rpm-ok\\n' >%{buildroot}/usr/bin/hello-rpm
chmod 755 %{buildroot}/usr/bin/hello-rpm
%files
/usr/bin/hello-rpm
SPEC
        rpmbuild -bb /root/rpmbuild/SPECS/hello-rpm.spec >/dev/null
        f=\$(ls /root/rpmbuild/RPMS/noarch/hello-rpm-1.0-1.noarch.rpm)
        curl -fsS --user admin:$TOKEN -T \$f $REG/rpm/upload
        test \$(curl -s -o /dev/null -w '%{http_code}' --user admin:$TOKEN -T \$f $REG/rpm/upload) = 409
        rpm -e --nodeps hello-rpm 2>/dev/null || true
        curl -fsS $REG/rpm.repo -o /etc/yum.repos.d/cove.repo
        dnf -y -q --disablerepo='*' --enablerepo=admin install hello-rpm >/dev/null
        test \"\$(hello-rpm)\" = rpm-ok
        rpm -q hello-rpm
    "
}

# conan 2 (pip install conan; point CONAN to the binary, default: conan in PATH or the venv of the worktrees).
client_conan() {
    local conan="${CONAN:-$(command -v conan || true)}"
    [ -n "$conan" ] || conan="$(dirname "$PWD")/.venv-pkg-b/bin/conan"
    [ -x "$conan" ] || { echo "client not available"; exit 77; }
    local d="$work/conan"; mkdir -p "$d/pkg"
    export CONAN_HOME="$d/home"
    cat >"$d/pkg/conanfile.py" <<'PY'
from conan import ConanFile
from conan.tools.files import save
import os

class Hello(ConanFile):
    name = "hello"
    version = "1.0"
    settings = "os", "arch"
    def package(self):
        save(self, os.path.join(self.package_folder, "hello.txt"), "conan-ok")
    def package_info(self):
        self.cpp_info.libs = []
PY
    "$conan" profile detect --force >/dev/null
    (cd "$d/pkg" && "$conan" create . >/dev/null && "$conan" create . --user team --channel stable >/dev/null)
    "$conan" remote add cove "$REG/conan"
    "$conan" remote login cove admin -p "$TOKEN"
    "$conan" upload "hello/1.0" -r cove -c
    "$conan" upload "hello/1.0@team/stable" -r cove -c
    "$conan" search "hello*" -r cove | grep -q "hello/1.0"
    "$conan" list "hello/1.0:*" -r cove | grep -q "hello/1.0"
    "$conan" remove "hello/*" -c >/dev/null
    "$conan" download "hello/1.0" -r cove >/dev/null
    "$conan" download "hello/1.0@team/stable" -r cove >/dev/null
    (cd "$d" && "$conan" install --requires=hello/1.0 -r cove >/dev/null)
    "$conan" cache path "hello/1.0:$("$conan" list "hello/1.0:*" --format=json | python3 -c 'import json,sys; d=json.load(sys.stdin); l=d["Local Cache"]["hello/1.0"]["revisions"]; print(next(iter(next(iter(l.values()))["packages"])))')" >/dev/null
    # Same content again is accepted; the revision stays one.
    "$conan" upload "hello/1.0" -r cove -c >/dev/null
    "$conan" remove "hello/1.0" -r cove -c
    "$conan" remove "hello/1.0@team/stable" -r cove -c
    [ -z "$("$conan" search "hello*" -r cove 2>&1 | grep -E '^ *hello/')" ]
}

# conda: micromamba (a static binary; set MICROMAMBA, default: micromamba in PATH or the one next to the worktrees).
client_conda() {
    local mm="${MICROMAMBA:-$(command -v micromamba || true)}"
    [ -n "$mm" ] || mm="$(dirname "$PWD")/.mm-pkg-b/bin/micromamba"
    [ -x "$mm" ] || { echo "client not available"; exit 77; }
    local d="$work/conda"; mkdir -p "$d"
    export MAMBA_ROOT_PREFIX="$d/root" CONDARC=/dev/null
    python3 - "$d" <<'PY'
import io, json, sys, tarfile, zipfile, hashlib
from compression import zstd
d = sys.argv[1]
def pkg(name, version, build, subdir, fmt):
    index = {"name": name, "version": version, "build": build, "build_number": 0, "depends": [],
             "subdir": subdir, "license": "MIT", "timestamp": 1700000000000}
    def tar(files, mode):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode=mode) as t:
            for n, c in files.items():
                i = tarfile.TarInfo(n); i.size = len(c); t.addfile(i, io.BytesIO(c))
        return buf.getvalue()
    info = {"info/index.json": json.dumps(index).encode(), "info/files": b"share/%s.txt\n" % name.encode()}
    body = {"share/%s.txt" % name: ("%s-ok" % name).encode()}
    if fmt == "tar.bz2":
        content = body["share/%s.txt" % name]
        paths = {"paths": [{"_path": "share/%s.txt" % name, "path_type": "hardlink", "size_in_bytes": len(content),
                            "sha256": hashlib.sha256(content).hexdigest()}], "paths_version": 1}
        data = tar({**info, **body, "info/paths.json": json.dumps(paths).encode()}, "w:bz2")
    else:
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as z:
            z.writestr("metadata.json", '{"conda_pkg_format_version": 2}')
            z.writestr("pkg-%s-%s-%s.tar.zst" % (name, version, build), zstd.compress(tar(body, "w:")))
            z.writestr("info-%s-%s-%s.tar.zst" % (name, version, build), zstd.compress(tar(info, "w:")))
        data = buf.getvalue()
    open("%s/%s-%s-%s.%s" % (d, name, version, build, fmt), "wb").write(data)
pkg("hellobz", "1.0", "0", "noarch", "tar.bz2")
pkg("hellozst", "2.0", "h0_0", "noarch", "conda")
PY
    curl -fsS --user "admin:$TOKEN" -T "$d/hellobz-1.0-0.tar.bz2" "$REG/conda/tools/hellobz-1.0-0.tar.bz2"
    curl -fsS --user "admin:$TOKEN" -T "$d/hellozst-2.0-h0_0.conda" "$REG/conda/tools/hellozst-2.0-h0_0.conda"
    test "$(curl -s -o /dev/null -w '%{http_code}' --user "admin:$TOKEN" -T "$d/hellobz-1.0-0.tar.bz2" "$REG/conda/tools/hellobz-1.0-0.tar.bz2")" = 409
    curl -fsS "$REG/conda/tools/noarch/repodata.json" | grep -q hellobz-1.0-0.tar.bz2
    "$mm" create -y -p "$d/env" --override-channels -c "$REG/conda/tools" hellobz hellozst
    test "$(cat "$d/env/share/hellobz.txt")" = hellobz-ok
    test "$(cat "$d/env/share/hellozst.txt")" = hellozst-ok
    curl -fsS -X DELETE --user "admin:$TOKEN" "$REG/conda/tools/noarch/hellobz-1.0-0.tar.bz2"
}

client_rubygems() {
    skip_unless have gem
    local d="$work/rubygems"; mkdir -p "$d/src/lib" "$d/home" "$d/bundle"
    cat >"$d/src/cove_demo.gemspec" <<'T'
Gem::Specification.new do |s|
  s.name = "cove_demo"; s.version = "1.2.3"; s.summary = "round trip"; s.description = "round trip of the gem server"
  s.authors = ["Admin"]; s.email = "admin@example.org"; s.homepage = "https://example.org/cove_demo"; s.licenses = ["MIT"]
  s.required_ruby_version = ">= 2.5"
  s.add_development_dependency "rake", ">= 1"
  s.files = ["lib/cove_demo.rb"]
end
T
    echo 'module CoveDemo; VALUE = "gem-ok"; end' >"$d/src/lib/cove_demo.rb"
    (cd "$d/src" && gem build cove_demo.gemspec >/dev/null)
    local syspath; syspath="$(gem env gempath)"
    export GEM_HOME="$d/home" GEM_PATH="$d/home:$syspath" GEM_SPEC_CACHE="$d/spec-cache"
    GEM_HOST_API_KEY="$TOKEN" gem push --host "$REG/rubygems" "$d/src/cove_demo-1.2.3.gem"
    ! GEM_HOST_API_KEY="$TOKEN" gem push --host "$REG/rubygems" "$d/src/cove_demo-1.2.3.gem" 2>/dev/null
    gem install cove_demo -v 1.2.3 --source "$REG/rubygems" --no-document --no-user-install --install-dir "$d/home"
    [ "$(ruby -e 'require "cove_demo"; puts CoveDemo::VALUE')" = gem-ok ]
    # Bundler reads the full index of the server.
    mkdir -p "$d/app" && cat >"$d/app/Gemfile" <<T
source "$REG/rubygems"
gem "cove_demo", "1.2.3"
T
    (cd "$d/app" && BUNDLE_PATH="$d/bundle" BUNDLE_APP_CONFIG="$d/app/.bundle" BUNDLE_ALLOW_DEPRECATED_HTTP_SOURCES=true bundle install && bundle exec ruby -e 'require "cove_demo"; abort unless CoveDemo::VALUE == "gem-ok"')
    GEM_HOST_API_KEY="$TOKEN" gem yank cove_demo -v 1.2.3 --host "$REG/rubygems"
    [ "$(curl -s -o /dev/null -w '%{http_code}' "$REG/rubygems/gems/cove_demo-1.2.3.gem")" = 404 ]
}

client_arch() {
    skip_unless have makepkg
    skip_unless have pacman
    skip_unless have unshare
    local d="$work/arch"; mkdir -p "$d/build" "$d/out" "$d/root" "$d/db" "$d/cache" "$d/gpg" "$d/hooks"
    cat >"$d/build/PKGBUILD" <<'T'
pkgname=hello-arch
pkgver=1.0
pkgrel=1
pkgdesc="round trip of the arch registry"
arch=('any')
license=('MIT')
package() {
    install -Dm755 /dev/stdin "$pkgdir/usr/bin/hello-arch" <<'S'
#!/bin/sh
echo arch-ok
S
}
T
    (cd "$d/build" && PKGDEST="$d/out" BUILDDIR="$d/build/b" SRCDEST="$d/build" makepkg -f --nodeps --skipinteg >/dev/null)
    local pkg; pkg="$(ls "$d"/out/hello-arch-1.0-1-any.pkg.tar.*)"
    curl -fsS --user "admin:$TOKEN" -T "$pkg" "$REG/arch/main"
    [ "$(curl -s -o /dev/null -w '%{http_code}' --user "admin:$TOKEN" -T "$pkg" "$REG/arch/main")" = 409 ]
    cat >"$d/pacman.conf" <<T
[options]
RootDir = $d/root
DBPath = $d/db
CacheDir = $d/cache
LogFile = $d/pacman.log
GPGDir = $d/gpg
HookDir = $d/hooks
Architecture = x86_64
DisableSandbox
SigLevel = Never
[cove]
Server = $AUTHED/arch/main/\$arch
T
    # pacman wants to be root: a user namespace maps the caller to root without any privilege.
    unshare -rm pacman --config "$d/pacman.conf" -Sy --noconfirm
    unshare -rm pacman --config "$d/pacman.conf" -S --noconfirm hello-arch
    [ "$("$d/root/usr/bin/hello-arch")" = arch-ok ]
    unshare -rm pacman --config "$d/pacman.conf" -Fy
    unshare -rm pacman --config "$d/pacman.conf" -F usr/bin/hello-arch | grep -q hello-arch
    curl -fsS --user "admin:$TOKEN" -X DELETE "$REG/arch/main/hello-arch/1.0-1/any"
    [ "$(curl -s -o /dev/null -w '%{http_code}' "$REG/arch/main/x86_64/hello-arch-1.0-1-any.pkg.tar.zst")" != 200 ]
}

for c in $ALL; do run_client "$c"; done
echo
echo "passed: ${pass[*]:-none}"
echo "skipped: ${skip[*]:-none}"
echo "failed: ${fail[*]:-none}"
[ ${#fail[@]} -eq 0 ]
