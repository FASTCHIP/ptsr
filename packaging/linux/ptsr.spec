Name:           ptsr
Version:        0.1.0~alpha.7
Release:        1%{?dist}
Summary:        PTSR — Personal Terminal for Sessions and Resources
License:        MIT AND OFL-1.1
ExclusiveArch:  x86_64
Source0:        ptsr-src.tar.gz
# Generated with cargo vendor --locked --versioned-dirs vendor on the build host.
Source1:        ptsr-vendor.tar.gz
# A distribution-reviewed Linux bundled license inventory and full license texts.
Source2:        ptsr-notices.tar.gz
BuildRequires:  cargo >= 1.94
BuildRequires:  rust >= 1.94
BuildRequires:  gcc, gcc-c++, pkgconfig, cmake, make, clang
BuildRequires:  pkgconfig(xkbcommon), pkgconfig(wayland-client), pkgconfig(x11)
BuildRequires:  desktop-file-utils
# MIT GSSAPI, linked by SONAME. No headers or unversioned linker symlink.
BuildRequires:  krb5-libs >= 1.21
Requires:       krb5-libs >= 1.21
Requires:       libxkbcommon, libX11, libXcursor, libXi, libXrandr, libGL

%description
Native SSH/SFTP, terminal and RDP preview. Linux secure credential storage
requires an unlocked Secret Service collection. No plaintext fallback.

%prep
%setup -q -n ptsr-src -a 1 -a 2
test -d vendor
test -s notices/THIRD-PARTY.txt
mkdir -p .cargo
printf '%s\n' '[source.crates-io]' 'replace-with = "vendored-sources"' '[source.vendored-sources]' 'directory = "vendor"' > .cargo/config.toml

%build
export CARGO_HOME="$PWD/.rpm-cargo-home"
export CARGO_NET_OFFLINE=true
cargo build --frozen --release --bin ptsr -p ptsr-app

%install
install -Dm755 target/release/ptsr %{buildroot}%{_bindir}/ptsr
install -Dm644 packaging/linux/ptsr.desktop %{buildroot}%{_datadir}/applications/ptsr.desktop

install -Dm644 crates/ptsr-desktop/assets/ptsr.png %{buildroot}%{_datadir}/icons/hicolor/256x256/apps/ptsr.png

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/ptsr.desktop
test -s %{buildroot}%{_datadir}/icons/hicolor/256x256/apps/ptsr.png
cli_version="$(%{buildroot}%{_bindir}/ptsr --version)" || exit 1
cargo_version="$(printf '%%s' '%{version}' | tr '~' '-')"
preview="$(sed 's/^[[:space:]]*//;s/[[:space:]]*$//;/^$/d' PREVIEW_BUILD)"
test -n "$preview"
test "$cli_version" = "PTSR $cargo_version ($preview)"

%files
%license LICENSE crates/ptsr-desktop/assets/fonts/LICENSE-OFL-1.1.txt notices/
%{_bindir}/ptsr
%{_datadir}/applications/ptsr.desktop
%{_datadir}/icons/hicolor/256x256/apps/ptsr.png

%changelog
* Fri Jan 01 2027 FASTCHIP - 0.1.0~alpha.7-1
- Use a saved RDP password after explicit per-login NTLM consent.
- Support system Kerberos on RED OS for the target and RD Gateway.

* Sat Dec 26 2026 FASTCHIP - 0.1.0~alpha.6-1
- Restore compatibility with Rust 1.94 for RDP clipboard replies.
- Use canonical local paths in Windows drag-and-drop tests.

* Sat Dec 26 2026 FASTCHIP - 0.1.0~alpha.5-1
- Update RDP file exchange, printing, reconnect and profile recovery.
- Check the staged launcher, icon and version during RPM builds.

* Fri Dec 25 2026 FASTCHIP - 0.1.0~alpha.4-1
- Update RDP input, display and gateway support, protected profiles and SFTP selection.
