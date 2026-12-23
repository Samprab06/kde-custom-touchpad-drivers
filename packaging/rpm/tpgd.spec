Name:           tpgd
Version:        0.2.0~dev
Release:        1%{?dist}
Summary:        Configurable precision touchpad gestures for Linux
License:        MIT AND Unicode-3.0
URL:            https://github.com/Samprab06/kde-custom-touchpad-drivers
Source0:        tpgd-source-0.2.0-dev.tar.gz
Source1:        tpgd-vendor.tar.gz
BuildRequires:  cargo >= 1.85
BuildRequires:  rust >= 1.85
BuildRequires:  gcc
BuildRequires:  python3
BuildRequires:  bash
Requires:       python3
Requires:       systemd
Requires:       systemd-udev
Requires:       sudo
Requires:       glib2
Recommends:     wireplumber
Requires:       libgcc
Requires:       glibc >= 2.39
Requires(preun): systemd
%global debug_package %{nil}

%description
An opt-in Wayland touchpad gesture daemon with a Fedora GNOME profile,
TOML configuration, offline gesture replay and a generic desktop mode.
Run tpgctl doctor before enabling the service.

%prep
%setup -q -n tpgd-source-0.2.0-dev -a 1

%build
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$PWD=/usr/src/tpgd"
cargo build --release --frozen -p tpgd

%check
cargo test --workspace --frozen
python3 -B packaging/test_render.py
python3 -B packaging/rpm/test_rpm.py
target/release/tpgd check-config profiles/fedora.toml
for trace in fixtures/synthetic/*.csv; do
    target/release/tpgd replay "$trace"
done

%install
install -Dm755 target/release/tpgd %{buildroot}%{_bindir}/tpgd
install -Dm755 packaging/rpm/tpgctl %{buildroot}%{_bindir}/tpgctl
install -Dm644 packaging/render.py %{buildroot}%{_libexecdir}/tpgd/render.py
install -Dm644 profiles/fedora.toml %{buildroot}%{_datadir}/tpgd/fedora.toml
python3 -I packaging/rpm/stage.py %{buildroot}

%preun
if [ "$1" -eq 0 ]; then
    if [ -d /run/systemd/system ]; then
        systemctl disable --now tpgd-control.socket >/dev/null 2>&1 || :
    fi
    rm -f /etc/systemd/system/tpgd-control.socket.d/50-tpgd-managed.conf \
          /etc/systemd/system/tpgd-control@.service.d/50-tpgd-managed.conf
fi

%files
%license LICENSE THIRD-PARTY-LICENSES
%doc README.md packaging/rpm/FEDORA.md
%{_bindir}/tpgd
%{_bindir}/tpgctl
%{_libexecdir}/tpgd/
%{_datadir}/tpgd/
%{_prefix}/lib/systemd/system/tpgd-control.socket
%{_prefix}/lib/systemd/system/tpgd-control@.service
%{_prefix}/lib/systemd/user/tpgd-client.service
