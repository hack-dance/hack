//! Keep the same Docker IDs for the explicit Compose and automatic selection tests.
use crate::common::Fixture;
use std::{fs, process::Command};

pub(crate) const DOCKER: &str = r#"
a=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
b=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
hash=dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd
running=false
members='[]'
if test -f "$HOME/running";then running=true;members="[\"$a\"]";fi
case "$1 $2" in
  "info --format") echo '{"id":"fixture-id","os":"linux"}' ;;
  "container ls") echo "{\"id\":\"$a\",\"name\":\"demo-api-1\",\"project\":\"demo\"}" ;;
  "volume ls") echo '{"id":"demo_db","name":"demo_db","project":"demo"}' ;;
  "network ls") echo "{\"id\":\"$b\",\"name\":\"demo_default\",\"project\":\"demo\"}" ;;
  "volume inspect") echo '{"id":"demo_db","name":"demo_db","project":"demo","native":"","storage":"db","createdAt":"2026-01-01T00:00:00Z","driver":"local","scope":"local","mountpoint":"/demo/data","options":null}' ;;
  "network inspect") cat <<ROW
{"id":"$b","name":"demo_default","project":"demo","native":null,"logical":"default","createdAt":"2026-01-01T00:00:00Z","driver":"bridge","scope":"local","internal":false,"containers":$members}
ROW
  ;;
  "container inspect")
    test "$5" = "$a"
    case "$4" in
      *config-hash*) echo "{\"id\":\"$a\",\"hash\":\"$hash\"}" ;;
      *State.Paused*)
        if $running;then state=running;else state=exited;fi
        echo "{\"id\":\"$a\",\"running\":$running,\"paused\":false,\"status\":\"$state\"}" ;;
      *project.config_files*) cat <<ROW
{"id":"$a","name":"/demo-api-1","project":"demo","native":"","service":"api","number":"1","oneoff":"False","running":$running,"workingDir":"$HOME/.hack","configFiles":"$HOME/.hack/docker-compose.yml","mounts":[{"type":"volume","name":"demo_db","source":"/demo/data","target":"/db","rw":true}],"networks":[{"id":"$b","name":"demo_default"}]}
ROW
      ;;
      *) exit 71;;
    esac ;;
  "compose --project-name") case "$*" in *--hash*)echo "api $hash";; *)exit 72;; esac ;;
  "container start") test "$3" = "$a";touch "$HOME/running";;
  "container exec")
    test -f "$HOME/.hack/.internal/legacy-compose-adoption-v1/mutation.lock/owner"
    test "$3" = --interactive;test "$4" = --tty
    test "$5" = "$a";test "$#" = 6
    test -t 0 && test -t 1 && test -t 2
    echo "$6" >> "$HOME/calls"
    stty -echo
    echo READY
    case "$6" in
      input) IFS= read -r response; test "$response" = 'literal $value';echo confirmed;exit 7 ;;
      interrupt) exec sleep 30 ;;
      *) exit 73;;
    esac ;;
  *) echo rejected >> "$HOME/calls"; exit 74;;
esac
"#;

pub(crate) fn command(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.env("HACK_RUNTIME_BACKEND", "compose");
    cmd
}
pub(crate) fn adopted() -> Fixture {
    let f = Fixture::new();
    adopt_at(&f, &f.path);
    f
}

pub(crate) fn adopt_at(f: &Fixture, root: &std::path::Path) {
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".hack/hack.config.json"), br#"{"name":"demo"}"#).unwrap();
    fs::write(root.join(".hack/docker-compose.yml"),"name: demo\nservices:\n  api:\n    image: busybox:1.37\n    volumes: [db:/db]\nvolumes:\n  db: {}\n").unwrap();
    f.script("docker", DOCKER);
    for args in [["config", "adopt"], ["up", "-d"]] {
        let result = command(f)
            .current_dir(root)
            .env("HOME", root)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?} failed: {result:?}");
    }
}

pub(crate) fn register(f: &Fixture) -> std::path::PathBuf {
    let state = f.path.join("state");
    fs::create_dir_all(&state).unwrap();
    let registry = serde_json::json!({"version":1,"projects":[{
        "id":"demo-id","name":"demo","repoRoot":f.path,"projectDir":f.path.join(".hack"),
        "projectDirName":".hack","createdAt":"2026-01-01T00:00:00.000Z"
    }]});
    fs::write(
        state.join("projects.json"),
        serde_json::to_vec(&registry).unwrap(),
    )
    .unwrap();
    state
}
