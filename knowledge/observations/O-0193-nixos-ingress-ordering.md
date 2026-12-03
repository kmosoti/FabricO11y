# NixOS ingress ordering

The NixOS 26.11 guest built and opened the package at source `c51f82a2`.
During activation of the canonical specialization, systemd dropped the
ingress socket's start job before DHCP completed. The ordering cycle ran
from the ingress socket through `network-online.target`, the DHCP service,
`basic.target`, and `sockets.target` back to the ingress socket.

The ingress socket now starts in `multi-user.target` after network
readiness. It declares the boot and shutdown dependencies it needs
explicitly. The loopback egress socket keeps its early socket activation.
The guest fixture checks the effective unit graph and waits for the
socket to listen.
