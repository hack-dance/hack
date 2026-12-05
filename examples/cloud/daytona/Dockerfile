# A Docker-capable Daytona snapshot. Hack is installed by hack-start.sh at
# run time, not here: a channel built into an image layer is refused.
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl git tmux \
 && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://get.docker.com | VERSION=28.3.3 sh -
