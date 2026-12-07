FROM alpine:3
RUN apk add --no-cache openssh-server-pam \
 && adduser -D -s /bin/sh tester && echo 'tester:testpass' | chpasswd \
 && adduser -D -s /bin/sh kbd && echo 'kbd:kbdpass' | chpasswd \
 && mkdir -p /etc/ssh/keys \
 && printf '%s\n' \
  'HostKey /etc/ssh/ssh_host_ed25519_key' \
  'SshdSessionPath /usr/lib/ssh/sshd-session.pam' \
  'SshdAuthPath /usr/lib/ssh/sshd-auth.pam' \
  'UsePAM yes' \
  'PubkeyAuthentication yes' \
  'PasswordAuthentication yes' \
  'KbdInteractiveAuthentication yes' \
  'PerSourcePenalties no' \
  'AuthorizedKeysFile /etc/ssh/keys/%u' \
  'AllowTcpForwarding yes' \
  'PermitRootLogin no' \
  'LogLevel VERBOSE' \
  'Match User kbd' \
  '  PasswordAuthentication no' \
  > /etc/ssh/sshd_config_test \
 && printf '%s\n' '#!/bin/sh' 'set -e' \
  'ssh-keygen -q -t ed25519 -N "" -f /etc/ssh/ssh_host_ed25519_key' \
  'printf "%s\n" "$AUTHORIZED_KEYS" > /etc/ssh/keys/tester' \
  'cp /etc/ssh/keys/tester /etc/ssh/keys/kbd' \
  'chmod 644 /etc/ssh/keys/*' \
  'exec /usr/sbin/sshd.pam -D -e -f /etc/ssh/sshd_config_test -p "${SSHD_PORT:-22}"' > /entry.sh \
 && chmod 755 /entry.sh
CMD ["/entry.sh"]
