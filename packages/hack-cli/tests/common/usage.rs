use super::common::Fixture;
pub fn install(f: &Fixture) {
    f.script("docker",r#"
case "$1" in
  ps)
    for row in a1:orchard:web b2:orchard:web c3:orchard--qa:web d4:other:db; do
      id=${row%%:*}
      name=${row#*:}
      printf '{"ID":"%s","Names":"app-%s","State":"running","Labels":"com.docker.compose.project=%s,com.docker.compose.service=%s"}\n' "$id" "$id" "${name%:*}" "${name#*:}"
    done
    echo '{"ID":"f6","Names":"job","State":"running","Labels":"com.docker.compose.oneoff=True,com.docker.compose.project=orchard,com.docker.compose.service=job"}'
    echo '{"ID":"g7","State":"exited","Labels":"com.docker.compose.project=orchard,com.docker.compose.service=debug"}'
    echo '{"ID":"h8","State":"running","Labels":"com.docker.compose.project=orchard,com.docker.compose.service=sidecar,hack.lifecycle.process=true"}'
    ;;
  inspect) exit 1;;
  stats)
    case " $* " in *" f6 "*|*" d4 "*|*" g7 "*|*" h8 "*) exit 5;; esac
    for id in a1 b2 c3; do
      case " $* " in *" $id "*) printf '{"ID":"%s","MemUsage":"1MiB / 16MiB","NetIO":"1.00GB / 0B","CPUPerc":"12.5%%","PIDs":"2"}\n' "$id";; *) exit 6;; esac
    done
    ;;
  *)exit 1;;
esac
"#);
}
