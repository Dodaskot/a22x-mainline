#!/bin/sh
# Runs on the phone. Writes every incoming SMS to disk and confirms it to the module only after the file was synced
# and read back. The file name is a hash of the message, so a repeated delivery does not create a second copy.
# v2 (n084+): the module's inbox2 adds the source SIM ("seq lane hex", lane 1 = SIM2); files are then named
# <hash>.sim1.hex / <hash>.sim2.hex so the same frame on both cards stays two messages. Without inbox2 (older
# module) the original "<hash>.hex" naming is kept.
umask 077; B=${A22X_SMS_DEBUGFS:-/sys/kernel/debug/a22x_sms}; F=$B/inbox; F2=$B/inbox2
I=${A22X_SMS_DIR:-/var/lib/a22x-sms}/inbox; S=${A22X_SMS_DIR:-/var/lib/a22x-sms}/status
mkdir -p "$I" || exit 1
echo "started $(cut -d' ' -f1 /proc/uptime)" > "$S"
valid_frame() {
  case $1 in *[!0-9a-fA-F]*) return 1;; esac
  [ "${#1}" -ge 12 ] && [ $((${#1} % 2)) -eq 0 ]
}
store() { # $1 seq, $2 suffix ('' or .simN), $3 hex
  q=$1; h=$3
  case $q in ''|*[!0-9]*) return 1;; esac
  valid_frame "$h" || return 1
  # bytes 3-5 (cause, id) may differ between deliveries of one message: hash the rest
  key=$(printf %s "$h" | cut -c1-4,11-) || return 1
  sum=$(printf %s "$key" | sha256sum) || return 1
  n=$(printf %s "$sum" | cut -c1-32) || return 1
  case $n in *[!0-9a-f]*) return 1;; esac
  [ "${#n}" -eq 32 ] || return 1
  f=$I/$n$2.hex
  [ ! -L "$f" ] || return 1
  if [ ! -e "$f" ]; then
    temp=$(mktemp "$I/.sms.XXXXXXXX") || return 1
    if ! printf '%s\n' "$h" > "$temp" || ! sync "$temp" ||
        ! mv -nT "$temp" "$f" || [ -e "$temp" ]; then
      rm -f "$temp"
      return 1
    fi
  else
    # A previous attempt may have completed rename but failed to sync.
    [ -f "$f" ] && sync "$f" || return 1
  fi
  sync "$I" && sync "$I/.." && sync "$I/../.." || return 1
  [ -f "$f" ] && [ ! -L "$f" ] || return 1
  IFS= read -r g < "$f" || return 1
  valid_frame "$g" || return 1
  bytes=$(wc -c < "$f") || return 1
  [ "$bytes" -eq $((${#g} + 1)) ] || return 1
  other=$(printf %s "$g" | cut -c1-4,11-) || return 1
  [ "$other" = "$key" ] || return 1
  printf '%s\n' "$q" > "$F" && echo "stored and confirmed $q$2 at $(cut -d' ' -f1 /proc/uptime)" >> "$S"
}
while :; do sleep "${A22X_SMS_TICK:-0.5}"; [ -e "$F" ] || continue
  if [ -e "$F2" ]; then
    while read -r q l h; do
      [ -n "$h" ] || continue
      case $l in 0) store "$q" .sim1 "$h";; 1) store "$q" .sim2 "$h";; *) ;; esac
    done < "$F2" 2>/dev/null
  else
    while read -r q h; do [ -n "$h" ] || continue; store "$q" '' "$h"; done < "$F" 2>/dev/null
  fi
  [ -n "$A22X_SMS_ONCE" ] && exit 0
done
