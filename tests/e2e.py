#!/usr/bin/env python3
"""Tests the service and sign-in against a fake GlobalProtect gateway.

Runs in private user, network and mount namespaces, so it needs no root and does not
touch the host network. Requires python3-dbus, python3-gi, openssl and dbus-daemon.

Usage: tests/e2e.py [target directory]
"""
import json, os, shutil, signal, socket, ssl, struct, subprocess, sys, tempfile, threading, time
from pathlib import Path
from urllib.parse import parse_qs

ROOT = Path(__file__).resolve().parent.parent
NAME = "io.github.gumbarros.GlobalProtectCosmic"
OBJECT = "/io/github/gumbarros/GlobalProtectCosmic"
LINK = Path("/sys/class/net/gpcosmic0")

if os.environ.get("GP_E2E") != "1":
    target = Path(sys.argv[1] if len(sys.argv) > 1 else ROOT / "target").resolve()
    env = dict(os.environ, GP_E2E="1")
    os.execvpe("unshare", ["unshare", "-Urnm", "--propagation", "private", sys.executable, __file__, str(target)], env)

import dbus, dbus.mainloop.glib, dbus.service
from gi.repository import GLib

target = Path(sys.argv[1])
work = Path(tempfile.mkdtemp(prefix="gp-e2e-"))


def sh(*args):
    subprocess.run(args, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


class Gateway:
    """Minimal portal and gateway with a password, an MFA code and an SSL tunnel."""

    def __init__(self, context):
        self.requests, self.hip, self.tunnels, self.refuse = [], [], [], False
        listener = socket.create_server(("0.0.0.0", 443))
        self.context = context
        threading.Thread(target=self.accept, args=(listener,), daemon=True).start()

    def accept(self, listener):
        while True:
            client, _ = listener.accept()
            threading.Thread(target=self.serve, args=(client,), daemon=True).start()

    def serve(self, client):
        try:
            with self.context.wrap_socket(client, server_side=True) as tls:
                stream = tls.makefile("rb")
                while line := stream.readline():
                    path, _, query = line.split()[1].decode().partition("?")
                    length = 0
                    while (header := stream.readline()) not in (b"\r\n", b""):
                        key, _, value = header.partition(b":")
                        if key.lower() == b"content-length":
                            length = int(value)
                    form = {k: v[0] for k, v in parse_qs(stream.read(length).decode() or query).items()}
                    self.requests.append(path)
                    if path == "/ssl-tunnel-connect.sslvpn" and not self.refuse:
                        tls.sendall(b"START_TUNNEL")
                        self.tunnels.append(tls)
                        return self.packets(tls, stream)
                    status, body = self.reply(path, form)
                    data = body.encode()
                    tls.sendall(f"HTTP/1.1 {status}\r\nContent-Type: application/xml\r\n{'x-private-pan-globalprotect: auth-failed' + chr(13) + chr(10) if status[0] == '5' else ''}Content-Length: {len(data)}\r\n\r\n".encode() + data)
        except OSError:
            pass

    def packets(self, tls, stream):
        while len(header := stream.read(16)) == 16:
            kind, size = struct.unpack(">HH", header[4:8])
            packet = bytearray(stream.read(size))
            if kind == 0x0800 and packet[9] == 1 and packet[20] == 8:  # answer pings
                packet[12:16], packet[16:20] = packet[16:20], packet[12:16]
                packet[20] = 0
                total = struct.unpack(">H", packet[22:24])[0] + 0x0800
                packet[22:24] = struct.pack(">H", (total & 0xFFFF) + (total >> 16))
                tls.sendall(header + packet)
            elif kind == 0:
                tls.sendall(header)

    def reply(self, path, form):
        page = path.rsplit("/", 1)[1]
        if page == "prelogin.esp":
            return "200 OK", "<prelogin-response><status>Success</status><authentication-message>Hello</authentication-message><username-label>Username</username-label><password-label>Password</password-label><panos-version>1</panos-version><region>US</region></prelogin-response>"
        if path == "/global-protect/getconfig.esp":
            if form.get("passwd") != "secret":
                return "512 Custom", "Invalid username or password"
            entries = "".join(f'<entry name="{host}"><description>{name}</description><priority-rule><entry name="Any"><priority>{i}</priority></entry></priority-rule></entry>' for i, (host, name) in enumerate([("dead.test", "Dead"), ("gw.test", "London")]))
            return "200 OK", f'<?xml version="1.0"?><policy><version>6.0.0</version><gateways><external><list>{entries}</list></external></gateways></policy>'
        if page == "login.esp":
            if form.get("passwd") == "secret":
                return "200 OK", 'var respStatus = "Challenge";\nvar respMsg = "Enter the code";\nthisForm.inputStr.value = "abcd";\n'
            if form.get("passwd") != "123456" or form.get("inputStr") != "abcd":
                return "512 Custom", "Invalid username or password"
            values = ["(null)", "cookie123", "persistent", "portal", form["user"], "auth", "vsys1", "domain", "(null)", "", "", "", "tunnel", "-1", "4100", "10.9.0.2", "", "", ""]
            return "200 OK", "<jnlp><application-desc>" + "".join(f"<argument>{v}</argument>" for v in values) + "</application-desc></jnlp>"
        if page == "getconfig.esp":
            return "200 OK", '<response status="success"><ip-address>10.9.0.2</ip-address><netmask>255.255.255.255</netmask><gw-address>127.0.0.1</gw-address><mtu>1400</mtu><ssl-tunnel-url>/ssl-tunnel-connect.sslvpn</ssl-tunnel-url><access-routes><member>10.9.0.0/24</member></access-routes></response>'
        if page == "hipreportcheck.esp":
            return "200 OK", '<response status="success"><hip-report-needed>yes</hip-report-needed></response>'
        if page == "hipreport.esp":
            self.hip.append(form.get("report", ""))
            return "200 OK", '<response status="success"/>'
        if page == "logout.esp":
            return "200 OK", '<response status="success"/>'
        return "502 Bad Gateway", ""


class Polkit(dbus.service.Object):
    allow, delay, calls = True, 0, 0

    @dbus.service.method("org.freedesktop.PolicyKit1.Authority", in_signature="(sa{sv})sa{ss}us", out_signature="(bba{ss})", async_callbacks=("done", "failed"))
    def CheckAuthorization(self, subject, action, details, flags, cancellation, done, failed):
        assert subject[0] == "system-bus-name" and action == NAME + ".manage"
        Polkit.calls += 1
        answer = (Polkit.allow, False, dbus.Dictionary({}, signature="ss"))
        GLib.timeout_add(int(Polkit.delay * 1000), lambda: done(answer) and False)


def wait(check, what, seconds=10):
    end = time.time() + seconds
    while time.time() < end:
        if value := check():
            return value
        time.sleep(0.05)
    raise AssertionError(f"timed out: {what}\n" + (work / "service.log").read_text()[-3000:])


def call(method):
    out = subprocess.run(["gdbus", "call", "--system", "-d", NAME, "-o", OBJECT, "-m", NAME + "1." + method], capture_output=True, text=True, timeout=20)
    assert out.returncode == 0, out.stderr
    return out.stdout


def status():
    return json.loads(call("Status").strip()[2:-3].replace("\\'", "'"))


def client(*args, answers=("me", "secret", "123456")):
    process = subprocess.Popen([target / "debug/examples/connect", *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    process.stdin.write("".join(f"{line}\n" for line in answers))
    process.stdin.flush()
    return process


def connect(*args, ok=True, **options):
    process = client(*args, **options)
    output = process.communicate(timeout=40)[0]
    assert (process.returncode == 0) == ok, output + (work / "service.log").read_text()[-3000:]
    return output


def main():
    sh("ip", "link", "set", "lo", "up")
    (work / "hosts").write_text("127.0.0.1 localhost vpn.test gw.test\n127.0.0.9 dead.test\n")
    sh("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", work / "ca.key", "-out", work / "ca.pem", "-days", "2", "-subj", "/CN=Test CA")
    (work / "ext").write_text("subjectAltName=DNS:vpn.test,DNS:gw.test\n")
    sh("openssl", "req", "-newkey", "rsa:2048", "-nodes", "-keyout", work / "key.pem", "-out", work / "csr.pem", "-subj", "/CN=vpn.test")
    sh("openssl", "x509", "-req", "-in", work / "csr.pem", "-CA", work / "ca.pem", "-CAkey", work / "ca.key", "-CAcreateserial", "-out", work / "cert.pem", "-days", "2", "-extfile", work / "ext")
    sh("mount", "--bind", work / "hosts", "/etc/hosts")
    sh("mount", "--bind", work / "ca.pem", os.path.realpath("/etc/ssl/certs/ca-certificates.crt"))
    shutil.copy("/etc/resolv.conf", work / "resolv.conf")
    sh("mount", "--bind", work / "resolv.conf", os.path.realpath("/etc/resolv.conf"))
    os.environ["SSL_CERT_FILE"] = str(work / "ca.pem")
    # Hides the real system bus, so nothing here can reach host services.
    sh("mount", "-t", "tmpfs", "tmpfs", "/run")

    (work / "bus.conf").write_text(f'<busconfig><type>system</type><listen>unix:path={work}/bus</listen><auth>EXTERNAL</auth><policy context="default"><allow user="*"/><allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/></policy></busconfig>')
    os.environ["DBUS_SYSTEM_BUS_ADDRESS"] = f"unix:path={work}/bus"
    children = [subprocess.Popen(["dbus-daemon", f"--config-file={work}/bus.conf", "--nofork"])]
    wait((work / "bus").exists, "message bus")
    dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
    bus = dbus.SystemBus()
    bus.set_exit_on_disconnect(False)
    owner = dbus.service.BusName("org.freedesktop.PolicyKit1", bus)
    polkit = Polkit(owner, "/org/freedesktop/PolicyKit1/Authority")
    threading.Thread(target=GLib.MainLoop().run, daemon=True).start()

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(work / "cert.pem", work / "key.pem")
    gateway = Gateway(context)
    libexec = work / "libexec"
    libexec.mkdir()
    shutil.copy(target / "debug/globalprotect-cosmic-service", libexec)
    shutil.copy(ROOT / "assets/vpnc-script", libexec)
    log = open(work / "service.log", "w")
    service = subprocess.Popen([libexec / "globalprotect-cosmic-service"], stdout=log, stderr=log)
    children.append(service)
    wait(lambda: subprocess.run(["gdbus", "call", "--system", "-d", NAME, "-o", OBJECT, "-m", NAME + "1.Status"], capture_output=True).returncode == 0, "service")
    try:
        def passed(name):
            print(f"ok - {name}", flush=True)

        output = connect("vpn.test", answers=("me", "wrong"), ok=False)
        assert "was not accepted" in output, output
        assert Polkit.calls == 0 and status()["phase"] == "Idle"
        passed("a wrong password never reaches the service")

        Polkit.allow = False
        output = connect("gw.test", "gateway", ok=False)
        assert "Administrator permission" in output, output
        assert not LINK.exists() and gateway.requests[-1] == "/ssl-vpn/logout.esp"
        Polkit.allow = True
        passed("a denied administrator prompt signs out and starts nothing")

        connect("vpn.test", "hip", answers=("me", "secret", "1", "me", "secret", "123456"))
        state = status()
        assert state["phase"] == "Connected" and state["gateway"] == "London", state
        assert state["transport"] == "SSL/TLS", state
        wait(lambda: gateway.hip, "HIP report")
        assert "<hip-report" in gateway.hip[0]
        sh("ping", "-c", "2", "-i", "0.2", "-W", "2", "10.9.0.1")
        wait(lambda: status()["received_bytes"] > 0, "traffic counters")
        passed("portal, gateway choice, MFA, HIP report and traffic")

        output = connect("gw.test", "gateway", ok=False)
        assert "already active" in output, output
        assert status()["phase"] == "Connected"
        passed("a second session is refused and the first one survives")

        # The connection drops, then the tunnel recovers by itself.
        gateway.tunnels[-1].shutdown(socket.SHUT_RDWR)
        wait(lambda: len(gateway.tunnels) == 2, "reconnect", 30)
        wait(lambda: status()["phase"] == "Connected", "recovery")
        sh("ping", "-c", "1", "-W", "2", "10.9.0.1")
        passed("the tunnel recovers from a dropped connection")

        calls = Polkit.calls
        call("Disconnect")
        assert not LINK.exists() and status()["phase"] == "Idle" and not status()["notice"]
        assert Polkit.calls == calls and "/ssl-vpn/logout.esp" in gateway.requests[-3:]
        routes = subprocess.run(["ip", "route"], capture_output=True, text=True).stdout
        assert "10.9.0" not in routes, routes
        passed("disconnect removes the interface and routes and signs out")

        connect("vpn.test", "auto", answers=("me", "secret", "me", "secret", "123456"))
        assert status()["gateway"] == "London"
        call("Disconnect")
        passed("auto select skips an unreachable gateway")

        Polkit.delay = 1.5
        process = client("gw.test", "gateway")
        calls = Polkit.calls
        wait(lambda: Polkit.calls > calls, "administrator prompt")
        process.kill()
        time.sleep(2.5)
        Polkit.delay = 0
        assert status()["phase"] == "Idle" and not LINK.exists()
        passed("closing the app during the administrator prompt stops the attempt")

        gateway.refuse = True
        output = connect("gw.test", "gateway", ok=False)
        assert "did not open a VPN tunnel" in output, output
        gateway.refuse = False
        assert status()["phase"] == "Idle" and not LINK.exists()
        passed("a refused tunnel reports an error")

        connect("gw.test", "gateway")
        service.send_signal(signal.SIGTERM)
        assert service.wait(timeout=15) == 0
        assert not LINK.exists()
        passed("stopping the service closes the tunnel")

        logged = (work / "service.log").read_text()
        assert "secret" not in logged and "123456" not in logged and "cookie123" not in logged, "secrets were logged"
        passed("the service log contains no secrets")
    finally:
        for child in children:
            child.kill()
        if os.environ.get("GP_E2E_LOG"):
            print((work / "service.log").read_text())
        shutil.rmtree(work, ignore_errors=True)


main()
