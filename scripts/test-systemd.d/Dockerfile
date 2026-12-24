# As new as possible: the program is built outside and brings its own needs.
FROM archlinux:latest
RUN pacman -Syu --noconfirm --needed systemd dbus libxcb libxkbcommon libxkbcommon-x11 && pacman -Scc --noconfirm
ARG USER_ID=1000
RUN useradd --create-home --uid $USER_ID otter
# It has no hardware to look after, and nothing of the network to change.
RUN systemctl mask systemd-udevd.service systemd-networkd.service systemd-resolved.service \
    systemd-timesyncd.service systemd-sysctl.service systemd-modules-load.service \
    systemd-udev-trigger.service systemd-homed.service console-getty.service getty.target
# The bus wants one, and systemd can't make it up without privileges.
RUN rm -f /etc/machine-id && systemd-machine-id-setup
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/lib/systemd/systemd"]
