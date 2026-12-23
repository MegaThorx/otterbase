FROM postgres:18.1-bookworm
RUN apt-get update -q && apt-get install -qy --no-install-recommends openssh-server \
    && rm -rf /var/lib/apt/lists/* /etc/ssh/ssh_host_*
