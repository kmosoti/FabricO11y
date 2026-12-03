{ pkgs, module, stateVersion }:
pkgs.testers.runNixOSTest {
  name = "fabrico11y-user-services";
  nodes.machine =
    { pkgs, ... }:
    let
      spindleConfig = pkgs.writeText "fabrico11y-test-spindle.toml" ''
        version = 1
        socket = "/run/user/1000/spindle/spindle.sock"
        storage = "/var/lib/fabrico11y/spindle"
        quota_bytes = 67108864
        max_connections = 16
        client_timeout_ms = 500
      '';
    in
    {
      imports = [ module ];
      system.stateVersion = stateVersion;
      virtualisation.memorySize = 2048;

      users.users.fabrictest = {
        isNormalUser = true;
        uid = 1000;
        linger = true;
      };
      users.users.observer = {
        isNormalUser = true;
        uid = 1001;
        linger = true;
      };

      systemd.tmpfiles.rules = [
        "d /var/lib/fabrico11y 0700 fabrictest users -"
        "d /var/lib/fabrico11y/collector 0700 fabrictest users -"
        "d /var/lib/fabrico11y/scratch 0700 fabrictest users -"
        "C /var/lib/fabrico11y/spindle.toml 0600 fabrictest users - ${spindleConfig}"
      ];

      services.fabrico11y = {
        enable = true;
        user = "fabrictest";
        dataDir = "/var/lib/fabrico11y/collector";
        scratchDir = "/var/lib/fabrico11y/scratch";
        spindleConfigFile = "/var/lib/fabrico11y/spindle.toml";
      };
      specialisation.canonical.configuration.services.fabrico11y = {
        serverConfigFile = "/var/lib/fabrico11y/server.toml";
        remoteProxy = {
          enable = true;
          role = "ingress";
          localAddress = "127.0.0.1";
          localPort = 17440;
          remoteEndpoint = "[2001:db8::10]:17440";
          freeBind = true;
          connectionsMax = 32;
          allowedPeerCidrs = [ "2001:db8::/64" ];
        };
      };
    };

  testScript = ''
    ${pkgs.lib.optionalString (stateVersion == "26.11") "from datetime import timedelta"}
    import json
    import shlex
    import textwrap
    import time

    def as_fabric(command):
        return (
            "runuser -u fabrictest -- env XDG_RUNTIME_DIR=/run/user/1000 "
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus "
            "sh -c " + shlex.quote(command)
        )

    state = "/var/lib/fabrico11y"
    socket = "/run/user/1000/spindle/spindle.sock"
    fabric = f"fabric --data-dir {state}/collector --tmp-dir {state}/scratch"
    local_ready = f"{fabric} production-ready --spindle-socket {socket} --json"
    deadline = ${if stateVersion == "26.11" then "timedelta(seconds=90)" else "90"}
    observer = "systemctl --user --machine=observer@"

    machine.start()
    machine.wait_for_unit("user@1000.service")
    machine.wait_for_unit("user@1001.service")
    machine.wait_until_succeeds(as_fabric(local_ready), timeout=deadline)
    machine.fail(as_fabric("systemctl --user is-active fabric-server.service"))
    machine.wait_until_succeeds(f"{observer} show-environment", timeout=deadline)
    machine.fail(f"{observer} is-active spindle.service")

    def assert_slice(unit):
        assert machine.succeed(
            as_fabric(f"systemctl --user show -p Slice --value {unit}")
        ).strip() == "fabrico11y.slice", unit

    assert_slice("spindle.service")
    assert_slice("fabric-daemon.service")

    origin = json.loads(machine.succeed(as_fabric(f"spindle status {socket}")))["status"]["origin"]
    run_id = "f404b128-2c19-412f-bcd0-823f9c1f1b31"
    report_id = "edd65cef-e5aa-4f95-8ae6-6b30f9edb662"
    def submission(run, report):
        record = json.dumps({
            "command": "record",
            "report_id": report,
            "context": {"run_id": run},
            "timestamp_ns": time.time_ns(),
            "data": {
                "kind": "agent_run", "agent": "nixos-smoke", "run_id": run,
                "duration_ns": 1000, "status": "ok",
            },
        })
        command = as_fabric(
            f"printf '%s\n' {shlex.quote(record)} | "
            f"fabric-adapter {socket} nixos-smoke --batch-outbox {state}/outbox"
        )
        return command, report

    def submit(request):
        command, report = request
        first_reply, *_ = machine.succeed(command).splitlines()
        reply = json.loads(first_reply)
        assert reply.get("report_id") == report and reply.get("receipt"), reply
        return reply["receipt"]

    def assert_record(run):
        records = machine.succeed(as_fabric(f"spindle export {socket}")).splitlines()
        matching = [row for row in records if json.loads(row)["data"].get("run_id") == run]
        assert len(matching) == 1, matching
        return matching[0]

    request = submission(run_id, report_id)
    receipt = submit(request)
    stored = assert_record(run_id)
    assert json.loads(stored)["identity"] == receipt["identity"]
    machine.succeed(as_fabric("systemctl --user restart spindle.service fabric-daemon.service"))
    machine.wait_until_succeeds(as_fabric(local_ready), timeout=deadline)
    assert submit(request) == receipt
    assert assert_record(run_id) == stored

    # Enroll the existing local origin in the optional receiver using private VM fixtures.
    endpoint = "127.0.0.1:17440"
    node_key = f"{state}/node.key"
    reader_key = f"{state}/reader.key"
    server_config = "\n".join([
        "version = 1",
        f'listen = "{endpoint}"',
        f'storage = "{state}/canonical"',
        f'projection = "{state}/projection"',
        "quota_bytes = 268435456",
        "projection_quota_bytes = 268435456",
        f'reader_credential_file = "{reader_key}"',
        "[[nodes]]",
        f"origin = {json.dumps(origin)}",
        f'credential_file = "{node_key}"',
    ])
    for key in [node_key, reader_key]:
        machine.succeed(as_fabric(
            f"umask 077; od -An -N32 -tx1 /dev/urandom | tr -d ' \\n' > {key}"
        ))
    machine.succeed(as_fabric(
        f"umask 077; printf '%s\n' {shlex.quote(server_config)} > {state}/server.toml"
    ))
    # NixOS activation snapshots the active targets before changing their dependencies.
    machine.wait_until_succeeds("systemctl is-active multi-user.target", timeout=deadline)
    machine.succeed("/run/booted-system/specialisation/canonical/bin/switch-to-configuration test")
    machine.succeed(as_fabric("systemctl --user daemon-reload"))
    machine.succeed(as_fabric("systemctl --user restart spindle.service fabric-daemon.service"))
    machine.succeed(as_fabric("systemctl --user is-active fabric-server.service"))
    assert_slice("fabric-server.service")
    machine.wait_for_unit("fabrico11y-remote-proxy.socket")
    proxy_socket = "fabrico11y-remote-proxy.socket"
    def proxy_unit_dependencies(property_name):
        return machine.succeed(
            f"systemctl show -p {property_name} --value {proxy_socket}"
        ).split()

    assert {"network-online.target", "sysinit.target"} <= set(proxy_unit_dependencies("After"))
    assert "sysinit.target" in proxy_unit_dependencies("Requires")
    assert "shutdown.target" in proxy_unit_dependencies("Before")
    assert "shutdown.target" in proxy_unit_dependencies("Conflicts")
    assert "sockets.target" not in proxy_unit_dependencies("Before")
    proxy_socket_listen = machine.succeed(
        "systemctl show -p Listen --value fabrico11y-remote-proxy.socket"
    ).strip()
    assert "[2001:db8::10]:17440" in proxy_socket_listen, proxy_socket_listen
    assert machine.succeed(
        "systemctl show -p FreeBind --value fabrico11y-remote-proxy.socket"
    ).strip() == "yes"
    proxy_props = {
        "Slice": "fabrico11y.slice",
        "MemoryMax": "67108864",
        "TasksMax": "64",
        "PrivateDevices": "yes",
        "ProtectKernelTunables": "yes",
        "ProtectKernelModules": "yes",
        "ProtectControlGroups": "yes",
        "RestrictNamespaces": "yes",
        "MemoryDenyWriteExecute": "yes",
        "LockPersonality": "yes",
        "NoNewPrivileges": "yes",
        "ProtectSystem": "strict",
        "ProtectHome": "yes",
    }
    for prop, expected in proxy_props.items():
        actual = machine.succeed(
            f"systemctl show -p {prop} --value fabrico11y-remote-proxy.service"
        ).strip()
        assert actual == expected, f"{prop}: {actual!r} != {expected!r}"
    proxy_exec = machine.succeed(
        "systemctl show -p ExecStart --value fabrico11y-remote-proxy.service"
    )
    assert "--exit-idle-time=60s" in proxy_exec and "127.0.0.1:17440" in proxy_exec, proxy_exec
    for proxy_unit in (proxy_socket, "fabrico11y-remote-proxy.service"):
        proxy_ip_deny = machine.succeed(
            f"systemctl show -p IPAddressDeny --value {proxy_unit}"
        )
        assert "0.0.0.0/0" in proxy_ip_deny or "any" in proxy_ip_deny, proxy_ip_deny
        proxy_ip_allow = machine.succeed(
            f"systemctl show -p IPAddressAllow --value {proxy_unit}"
        )
        assert "127.0.0.0/8" in proxy_ip_allow and "2001:db8::/64" in proxy_ip_allow, proxy_ip_allow

    mesh_addresses = ("2001:db8::10", "2001:db8::20", "2001:db9::20")
    for address in mesh_addresses:
        machine.succeed(f"ip -6 address add {address}/128 dev lo nodad")
    allowed, refused = mesh_addresses[1:]
    for peer in (allowed, refused):
        machine.succeed(f"ip -6 route get {mesh_addresses[0]} from {peer}")
    peer_check = """
    import socket
    import sys

    peer, destination, allow = sys.argv[1:]
    with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as client:
        client.settimeout(2)
        client.bind((peer, 0))
        try:
            client.connect((destination, 17440))
        except TimeoutError:
            if allow == "yes":
                raise
        else:
            assert allow == "yes", "out-of-scope peer established a connection"
            assert client.getpeername()[0] == destination
    """
    for peer, allow in ((allowed, "yes"), (refused, "no"), (allowed, "yes")):
        machine.succeed(
            f"${pkgs.python3}/bin/python3 -c {shlex.quote(textwrap.dedent(peer_check))} "
            f"{peer} {mesh_addresses[0]} {allow}"
        )
    for address in reversed(mesh_addresses):
        machine.succeed(f"ip -6 address del {address}/128 dev lo")
    machine.wait_until_succeeds(f"{observer} show-environment", timeout=deadline)
    machine.fail(f"{observer} is-active fabric-server.service")

    connection = f"FABRIC_ENDPOINT={endpoint} FABRIC_CREDENTIAL_FILE={reader_key}"
    progress = json.loads(machine.succeed(as_fabric(f"{connection} fabric-query progress")))
    authority = progress["authority"]
    forwarding = "\n".join([
        "",
        "[forwarding]",
        f'endpoint = "{endpoint}"',
        f"authority = {json.dumps(authority)}",
        f'credential_file = "{node_key}"',
        "reclaim_confirmed = false",
    ])
    machine.succeed(as_fabric(f"printf '%s\n' {shlex.quote(forwarding)} >> {state}/spindle.toml"))
    machine.succeed(as_fabric("systemctl --user restart spindle.service fabric-daemon.service"))
    receiver = f"--server-endpoint {endpoint} --reader-credential-file {reader_key}"
    production = f"{local_ready} --require-canonical {receiver}"
    ready = json.loads(machine.wait_until_succeeds(as_fabric(production), timeout=deadline))["data"]
    assert ready["canonical_authority"] == authority
    def assert_canonical(receipt):
        projected = json.loads(machine.wait_until_succeeds(as_fabric(
            f"printf '%s\n' {shlex.quote(json.dumps(receipt))} | "
            f"{fabric} projection-ready --target canonical --authority {shlex.quote(authority)} "
            f"--origin {shlex.quote(origin)} --receipt - --wait 15s --json {receiver}"
        ), timeout=deadline))["data"]
        assert projected["status"] == "visible", projected
        assert projected["record_id"] == receipt["id"] and projected["identity"] == receipt["identity"], projected
        assert projected["origin"] == origin and projected["authority"] == authority, projected

    assert_canonical(receipt)
    machine.succeed(as_fabric("systemctl --user mask --now fabric-server.service"))
    assert machine.succeed(as_fabric(
        "systemctl --user show -p LoadState --value fabric-server.service"
    )).strip() == "masked"
    machine.fail(as_fabric(f"{connection} fabric-query progress"))
    outage_run = "63eaf90d-a052-47e9-95b0-a5fb0222fea3"
    outage_request = submission(outage_run, "c1790499-10f7-4beb-aceb-b21cb88e8c67")
    outage_receipt = submit(outage_request)
    outage_record = assert_record(outage_run)
    assert json.loads(outage_record)["identity"] == outage_receipt["identity"]
    assert submit(outage_request) == outage_receipt
    assert assert_record(outage_run) == outage_record
    machine.fail(as_fabric(f"{connection} fabric-query progress"))
    machine.succeed(as_fabric("systemctl --user unmask fabric-server.service"))
    machine.succeed(as_fabric("systemctl --user start fabric-server.service"))
    assert_canonical(outage_receipt)

    for unit in ("spindle.service", "fabric-daemon.service", "fabric-server.service"):
        pid = int(machine.succeed(as_fabric(f"systemctl --user show -p MainPID --value {unit}")))
        assert pid > 0, unit
        rss = int(machine.succeed(f"awk '/^VmRSS:/ {{ print $2 }}' /proc/{pid}/status"))
        fds = int(machine.succeed(f"ls -1 /proc/{pid}/fd | wc -l"))
        assert 0 < rss < 100 * 1024 and 0 < fds < 64, (unit, rss, fds)
        machine.log(f"{unit} after receiver catch-up: RSS {rss} KiB, {fds} open FDs")

    machine.succeed(as_fabric("systemctl --user stop fabric-daemon.service spindle.service fabric-server.service"))
    machine.succeed(f"test -d {state}/spindle && test -d {state}/canonical && test -d {state}/projection")
  '';
}
