stage=15
test "$action" = retired
number "$observed_pid"; number "$observed_born"; number "$observed_kernel"
test "$observed_pid" -gt 1
stage=16
if test -e "/proc/$observed_pid"; then
 test -r "/proc/$observed_pid/stat"
 current_born=$(sed 's/.*) //' "/proc/$observed_pid/stat" | awk '{print $20}')
 number "$current_born"
 if test "$current_born" = "$observed_born"; then
  test "$(sed 's/.*) //' "/proc/$observed_pid/stat" | cut -d' ' -f1)" = Z
 fi
fi
stage=15
test "$phase" = stopped
stage=17
test ! -L "$base"
test ! -e "$root"; test ! -L "$root"
stage=18
test ! -e "$socket"; test ! -L "$socket"
# The listener belonged to the captured helper in its target network namespace.
# This proves that helper generation exited and its owned allocation/path vanished;
# it does not claim a global scan proved closure of every transferred/inherited FD.
# The qualified helper does not fork or transfer descriptors via SCM_RIGHTS.
printf 'relay-retired-v1\n'
