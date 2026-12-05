# Docker CE (it ships the /etc/init.d/docker script `service docker start`
# needs; Ubuntu's docker.io package does not), fuse-overlayfs, legacy
# iptables and a sudo user in the docker group. Hack itself is installed by
# .cursor/hack-install.sh at run time, not here.
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git sudo fuse-overlayfs iptables tmux \
 && install -m 0755 -d /etc/apt/keyrings \
 && curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc \
 && echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" \
      > /etc/apt/sources.list.d/docker.list \
 && apt-get update && apt-get install -y --no-install-recommends \
      docker-ce docker-ce-cli containerd.io docker-compose-plugin \
 && rm -rf /var/lib/apt/lists/*
RUN update-alternatives --set iptables /usr/sbin/iptables-legacy \
 && update-alternatives --set ip6tables /usr/sbin/ip6tables-legacy
RUN mkdir -p /etc/docker && printf '{"storage-driver":"fuse-overlayfs"}\n' > /etc/docker/daemon.json
RUN (id ubuntu >/dev/null 2>&1 || useradd -m -s /bin/bash ubuntu) \
 && echo 'ubuntu ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/ubuntu \
 && usermod -aG docker ubuntu
USER ubuntu
