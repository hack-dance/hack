# Fake hackd for the usage drives (visible and hidden): answers GET /v1/status
# and /v1/projects with two running Compose projects:
#   - "demo" (api and db) plus a running branch instance "preview" (demo--preview)
#   - "partial" (api and db) used as the missing-sample negative control
# Nothing else.
import json, os, socket, sys

sock_path = sys.argv[1]
demo_root = sys.argv[2]
if len(sys.argv) >= 5:
    partial_root, version = sys.argv[3], sys.argv[4]
else:
    partial_root, version = None, sys.argv[3]

os.makedirs(os.path.dirname(sock_path), mode=0o700, exist_ok=True)
try:
    os.unlink(sock_path)
except FileNotFoundError:
    pass

projects = [{
    "name": "demo",
    "status": "running",
    "repo_root": demo_root,
    "defined_services": ["api", "db"],
    "runtime": {
        "project": "demo",
        "working_dir": demo_root,
        "services": [
            {"service": "api", "containers": [
                {"id": "demo-api-0001", "state": "running", "status": "Up 1 minute", "working_dir": demo_root}]},
            {"service": "db", "containers": [
                {"id": "demo-db-0001", "state": "running", "status": "Up 1 minute", "working_dir": demo_root}]},
        ],
    },
    "branch_runtime": [{
        "branch": "preview",
        "compose_project": "demo--preview",
        "checkout_verified": True,
        "runtime": {
            "project": "demo--preview",
            "working_dir": demo_root,
            "services": [
                {"service": "api", "containers": [
                    {"id": "demo-prev-api1", "state": "running", "status": "Up 1 minute", "working_dir": demo_root}]},
                {"service": "db", "containers": [
                    {"id": "demo-prev-db01", "state": "running", "status": "Up 1 minute", "working_dir": demo_root}]},
            ],
        },
    }],
}]

if partial_root:
    projects.append({
        "name": "partial",
        "status": "running",
        "repo_root": partial_root,
        "defined_services": ["api", "db"],
        "runtime": {
            "project": "partial",
            "working_dir": partial_root,
            "services": [
                {"service": "api", "containers": [
                    {"id": "part-api-0001", "state": "running", "status": "Up 1 minute", "working_dir": partial_root}]},
                {"service": "db", "containers": [
                    {"id": "part-db-0001", "state": "running", "status": "Up 1 minute", "working_dir": partial_root}]},
            ],
        },
    })

bodies = {
    "/v1/status": {"status": "running", "version": version, "pid": os.getpid()},
    "/v1/projects": {
        "runtime_ok": True,
        "projects": projects,
    },
}

s = socket.socket(socket.AF_UNIX)
s.bind(sock_path)
s.listen(8)
while True:
    c, _ = s.accept()
    req = b""
    while b"\r\n\r\n" not in req:
        chunk = c.recv(4096)
        if not chunk:
            break
        req += chunk
    path = req.split(b" ")[1].decode().split("?")[0] if req.count(b" ") >= 2 else "/"
    body = json.dumps(bodies.get(path, {"error": "not in the fake"})).encode()
    status = "200 OK" if path in bodies else "404 Not Found"
    c.sendall(f"HTTP/1.1 {status}\r\nContent-Type: application/json\r\n"
              f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n".encode() + body)
    c.close()
