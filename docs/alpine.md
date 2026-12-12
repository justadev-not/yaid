# Alpine reference integration

This profile is for a disposable Alpine 3.25 VM. Retain the original init.
OpenRC stays installed; yaid does not run its scripts or runlevels. External
utilities perform distribution-specific work under native yaid supervision.

## Install Alpine in a VM

Do not create a replacement disk if you want to keep your existing VM. Shut
it down first and back up the qcow2. For a fresh install:

```sh
mkdir -p ~/yaid-alpine-vm
cd ~/yaid-alpine-vm
ISO=alpine-standard-3.25.0-x86_64.iso
BASE=https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/x86_64
curl -fLO "$BASE/$ISO"
curl -fLO "$BASE/$ISO.sha256"
sha256sum -c "$ISO.sha256"
qemu-img create -f qcow2 alpine.qcow2 20G
qemu-system-x86_64 -enable-kvm -cpu host -smp 4 -m 4096 \
  -drive file=alpine.qcow2,format=qcow2,if=virtio \
  -nic user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:2222-:22 \
  -usb -device usb-tablet -monitor stdio -cdrom "$ISO" -boot once=d
```

In the guest log in as root, run `setup-alpine`. Choose eth0 DHCP, root
password, hostname alpine, a non-root builder account, a package mirror,
OpenSSH if desired, disk vda and sys install (this erases the VM disk).
Use a plain ext4 root, no LVM/encryption for this reference profile.
Power off. Subsequent host launch:

```sh
qemu-system-x86_64 -enable-kvm -cpu host -smp 4 -m 4096 \
  -drive file=alpine.qcow2,format=qcow2,if=virtio \
  -nic user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:2222-:22 \
  -usb -device usb-tablet -monitor stdio
```

Boot the normal Alpine entry without init= for package installation or configuration. Confirm `cat /proc/1/comm`, `ip link`, `cat /etc/fstab`. Do not
upgrade the running init binary/profile while testing yaid.

## Build prerequisites

Enable the community repository for your installed Alpine release if needed
(`setup-apkrepos -o` is an interactive option). Do not mix edge packages into
stable Alpine. Install:

```sh
apk update
apk add alpine-sdk abuild-sudo cargo rust lld binutils util-linux util-linux-misc mount e2fsprogs procps iproute2 openssh mdev-conf
```

Create builder only if missing (`adduser builder`), then:

```sh
addgroup builder abuild
rustc -Vv
```

The recipe detects Alpine's native target (e.g. x86_64-alpine-linux-musl); Rust 1.100+
required. No sed patch to the APKBUILD and no manual target flags are needed.

## Transfer the source

On your host, in the directory containing the source archive:

```sh
python3 -m http.server 8000 --bind 127.0.0.1
```

On the VM as root:

```sh
cd /tmp
wget http://10.0.2.2:8000/yaid-0.1.0-source.tar.gz
```

QEMU user networking exposes the host loopback through 10.0.2.2. Stop the
HTTP server after transfer. Alternatively use scp to builder if configured.

## Build and sign the APK

Guest root:

```sh
su - builder
```

Builder:

```sh
mkdir -p ~/aports/local/yaid
cd ~/aports/local/yaid
cp /tmp/yaid-0.1.0-source.tar.gz .
tar -xOf yaid-0.1.0-source.tar.gz yaid-0.1.0/integrations/alpine/APKBUILD > APKBUILD
```

If no existing signing key is configured, run `abuild-keygen -a -n` as
builder. Reuse an existing signing key if available. Exit to root.
Trust the builder's public key BEFORE `abuild -r` builds the repository index:

```sh
find /home/builder/.config/abuild /home/builder/.abuild -name '*.pub' 2>/dev/null
```

Copy the public key you actually generated (new abuild uses the first path;
older abuild may use the second). For a normal 3.25 setup:

```sh
cp /home/builder/.config/abuild/*.pub /etc/apk/keys/
su - builder
```

Builder:

```sh
cd ~/aports/local/yaid
abuild checksum
abuild -r
find ~ -name 'yaid-0.1.0-r0.apk'
```

Do not use `--allow-untrusted` to mask a key error. The package may be in
`~/.local/share/abuild/local/x86_64/`, not `~/packages`. Exit to root:

```sh
APK=$(find /home/builder -name 'yaid-0.1.0-r0.apk' | head -n 1)
test -n "$APK" && apk add "$APK"
```

Check `apk info -L yaid`, `yaau --version`, `ls -l /sbin/init /usr/bin/yaid`.
The package installs under /usr/bin (Alpine packaging convention) and ships a doc
subpackage. The recipe never replaces /sbin/init or activates a profile.

## Activate a profile (root, using the original init)

If `/etc/yaid` already exists, preserve it at an unused backup path before generating a profile:

```sh
mv /etc/yaid /root/yaid-previous-backup
```

Skip that command on a fresh install. Check `ip link` for the actual interface.
Select ONE of the following profiles, not both. The installer refuses an
existing /etc/yaid and stages the new configuration before renaming it.

Minimal console/server:

```sh
/usr/share/yaid/alpine/apply-profile eth0 tty1 minimal
```

Desktop (includes the same basic services; uses eudev rather than mdev):

```sh
apk add xorg-server xf86-input-libinput xinit eudev mesa-dri-gallium xfce4 xfce4-terminal dbus dbus-x11 elogind polkit-elogind gvfs font-dejavu shadow-login
/usr/share/yaid/alpine/apply-profile eth0 tty1 desktop
```

Do not invoke setup-desktop or OpenRC under yaid. The desktop profile manages
D-Bus, udev and elogind, prepares ephemeral directories on each boot and
waits for control/bus readiness. Elogind alone opts out of yaid's cgroup
containment because it manages session cgroups itself. All other applicable
services remain contained; cgroups are globally enabled by default. This is
not a delegation sandbox. If packages differ on your release, check the
installer's diagnostics and use the matching stable repository.

Run `yaau check` as root before reboot; it uses the strict shared parser.
Check `cat /etc/yaid/yaid.conf`, `ls /etc/yaid/services`. In both profiles
network readiness is an optional dependency and getty is ordered after its
bounded wait; loss of networking does not permanently prevent local login.
The primary getty uses `after_boot = true` and is a direct optional
`wants` of the default target. PID 1 finishes boot reporting before spawning
it. It is not included in the reported boot success; inspect its status
separately. The package never overwrites an existing configuration.
For a separate authenticated recovery terminal that does not wait on these
optional jobs, select a fourth installer argument, e.g. `tty2` or `ttyS0`
(with a QEMU serial device and the corresponding terminal available). The minimal
profile uses mdev coldplug and configured modules, not a universal hotplug
manager. The desktop profile uses eudev for hardware modalias loading. The
reference profile mounts local ext4/vfat entries; other storage arrangements,
static networking, NTP and package-specific services need explicit configuration.
Existing /etc/modules entries still apply and optional failures produce warnings.

## Boot yaid

Guest: `reboot`. At the BIOS/Extlinux menu press Tab, retain all existing
arguments, append:

```
init=/usr/bin/yaid
```

For this trusted local disposable VM only, optionally append
`yaid.emergency_shell=1`. For GRUB use e then edit linux line, Ctrl-X to boot.
Do not save bootloader changes or overwrite /sbin/init. If yaid fails,
reboot without the added argument to return to OpenRC.

## Check the installation

Log in normally. Check individually:

```sh
readlink -f /proc/1/exe
yaau --version
yaau list
yaau status network-ready.service
ip addr show eth0
ip route
ping -c 3 alpinelinux.org
yaau status seedrng.service
yaau status modules.service
yaau logs
```

Expect the selected target to reach Active. A clean boot is green; warning
exit of an optional task is yellow; genuine failure red. Captured service
stderr is visible in root `yaau logs`, not unprivileged logs or the kernel log.
Check `apk update`, ordinary package installation, service restart, and
reload of an unchanged configuration; compare PIDs before and after reload.
Do not use another init's service commands as a substitute for yaau.

For desktop, log in directly as a fresh non-root user (create with `adduser desktoptest`
if needed). Check `id` and do not add `input`, `video` or `tty` groups for
the session-based device-permission acceptance test. Shadow login/PAM must register the session with elogind; check
`loginctl list-sessions`, `echo "$XDG_RUNTIME_DIR"` and inspect the distribution
PAM login configuration if the session is missing. Do not bypass permissions
by running the desktop as root. The shipped desktop getty selects the installed
PAM login executable from the installed provider, and checks for pam_elogind
in the known Alpine login/session chain. Local files in `/etc/pam.d` take
precedence over the distribution defaults in `/usr/lib/pam.d`. It does not modify PAM policy or
automatically add broad device-access groups. This checks configuration,
not actual session registration. As that user:

```sh
echo 'exec dbus-run-session startxfce4' > ~/.xinitrc
startx -- -keeptty
```

Inside XFCE terminal, `readlink -f /proc/1/exe`, `yaau list`, `loginctl
list-sessions`. Test input, graphics, session D-Bus, Polkit, log out/in.
Check `yaau status dbus.service`, `yaau status udev.service`, `yaau status
elogind.service`: the first two should be managed and elogind uncontained.
Check `cat /etc/yaid/yaid.conf` still contains cgroups = true, and ordinary
service directories remain under `/sys/fs/cgroup/yaid`. If startup fails,
root logs and the Xorg log identify the next problem. The readiness probe queries the bus owner PID and compares it with yaau
status, without activating login1. Other D-Bus clients may still race.
If input is lost in QEMU, the host terminal monitor has `sendkey ctrl-alt-f1`;
this works without an SSH connection (if X owns VT1, switch to another
configured login terminal or reboot safely). No root Xorg workaround.

Test persistence: write a file in /root, plain BusyBox reboot, reselect yaid,
check the file, then poweroff. Repeat with `yaau reboot` and desktop power
requests. Inspect shutdown messages. Test explicit stop/restart and descendant
cleanup on a disposable test service, not an SSH service being used remotely.
Test rejection of non-root administrative commands. See testing.md for core
and cross-architecture fixtures. Check a second boot as well.

## Example session

![XFCE desktop on Alpine 3.25, with a terminal showing yaid as PID 1 and active D-Bus, udev and elogind services](screenshots/alpine-xfce.png)

This is the tested x86-64 QEMU/KVM desktop. The graphical session belongs to
an ordinary user; the terminal has been elevated for inspection. D-Bus and
udev are contained, while elogind manages its own cgroups. The corresponding
[boot console](screenshots/alpine-boot.png) reports a clean 585 ms initialization
with 29 loaded service definitions. This is an example, not a promise of boot
speed or universal desktop compatibility. See [testing](testing.md) for the
validation scope.

## References

- Alpine downloads: https://alpinelinux.org/downloads/
- Alpine installation: https://wiki.alpinelinux.org/wiki/Installation
- Alpine mkinitfs: https://gitlab.alpinelinux.org/alpine/mkinitfs
- Alpine abuild: https://gitlab.alpinelinux.org/alpine/abuild
- Alpine packages: https://pkgs.alpinelinux.org/
- Linux cgroups v2: https://docs.kernel.org/admin-guide/cgroup-v2.html
- elogind: https://github.com/elogind/elogind
