FROM debian:12
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq istgt iproute2 python3 procps libaio1 dmsetup >/dev/null && rm -rf /var/lib/apt/lists/*
