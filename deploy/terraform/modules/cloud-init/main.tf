# How every celeiro node is set up, whatever the cloud: the latest release
# (then the node updates itself), deploy/celeiro.service, /etc/celeiro/env, and the cloud's own
# files and steps before celeiro starts. As a cloud-config (`user_data`), or
# as a script run at every boot (`script`) where the image has no cloud-init.

terraform {
  required_version = ">= 1.9"
}

variable "github_mirror" {
  description = "Stands in for https://github.com: where nodes install celeiro's latest release from."
  type        = string
  default     = null
}

variable "env" {
  description = "/etc/celeiro/env, read by systemd only (root, 0600)."
  type        = map(string)
  validation {
    condition     = alltrue([for k, v in var.env : can(regex("^[A-Z_][A-Z0-9_]*$", k)) && !can(regex("[\n\r]", v))])
    error_message = "env keys must be shell variable names and values a single line."
  }
}

variable "hostname" {
  description = "Where the platform doesn't name the machine (Proxmox with your own user data)."
  type        = string
  default     = null
}

variable "ssh_authorized_keys" {
  description = "Keys for the image's default user."
  type        = list(string)
  default     = []
}

variable "files" {
  description = "Extra files: path, content, permissions."
  type        = list(object({ path = string, content = string, permissions = string }))
  default     = []
}

variable "packages" {
  description = "Extra Debian packages."
  type        = list(string)
  default     = []
}

variable "before_start" {
  description = "Commands run after installing, before celeiro starts."
  type        = list(string)
  default     = []
}

variable "environment_files" {
  description = "More environment files for celeiro.service, written by a step before it starts."
  type        = list(string)
  default     = []
}

variable "unit_after" {
  description = "Units celeiro.service must start after (and wants)."
  type        = list(string)
  default     = []
}

locals {
  github = coalesce(var.github_mirror, "https://github.com")
  # celeiro-install: the latest release for this machine, checked, into
  # /opt/celeiro/<version>, made `current` when there is none yet. From then
  # on the node updates itself (CELEIRO_INSTALL_DIR in celeiro.service), and
  # goes to the version the cluster runs before it serves.
  # The node binary was `celeiro` before the rename and is `celeirod` now,
  # which the unit file runs: a release dir an updater of that age wrote
  # carries `celeiro` only, so both names are filled in, here and in a release.
  install = <<-SH
    #!/bin/sh
    set -eu
    both() {
      [ -e "$1/celeirod" ] || ln -s celeiro "$1/celeirod"
      [ -e "$1/celeiro" ] || ln -s celeirod "$1/celeiro"
      chown -h celeiro:celeiro "$1/celeirod" "$1/celeiro"
    }
    if [ -e /opt/celeiro/current ]; then
      for l in current previous; do
        if [ -e "/opt/celeiro/$l" ]; then both "$(readlink -f "/opt/celeiro/$l")"; fi
      done
      exit 0
    fi
    f="celeiro-linux-$(dpkg --print-architecture).tar.gz"
    url="${local.github}/corrreia/celeiro/releases/latest/download"
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    cd "$tmp"
    curl -fsSLo "$f" "$url/$f"
    curl -fsSLo "$f.sha256" "$url/$f.sha256"
    sha256sum -c "$f.sha256"
    tar xzf "$f"
    [ -f celeirod ] || cp celeiro celeirod
    v=$(./celeirod --version | cut -d' ' -f2)
    install -d -o celeiro -g celeiro -m 0755 /opt/celeiro "/opt/celeiro/$v"
    install -o celeiro -g celeiro -m 0755 celeirod workerd "/opt/celeiro/$v/"
    both "/opt/celeiro/$v"
    ln -sfn "$v" /opt/celeiro/current
    chown -h celeiro:celeiro /opt/celeiro/current
  SH

  dropin = length(var.unit_after) + length(var.environment_files) == 0 ? [] : [{
    path        = "/etc/systemd/system/celeiro.service.d/cloud.conf"
    permissions = "0644"
    content = join("", concat(
      ["[Unit]\n"],
      [for u in var.unit_after : "After=${u}\nWants=${u}\n"],
      ["[Service]\n"],
      [for f in var.environment_files : "EnvironmentFile=${f}\n"],
    ))
  }]

  files_all = concat(
    [
      { path = "/usr/local/sbin/celeiro-install", permissions = "0755", content = local.install },
      { path = "/etc/systemd/system/celeiro.service", permissions = "0644", content = file("${path.module}/../../../celeiro.service") },
      { path = "/etc/sysctl.d/60-celeiro.conf", permissions = "0644", content = file("${path.module}/../../../sysctl.conf") },
      {
        path        = "/etc/celeiro/env"
        permissions = "0600"
        content     = join("", [for k in sort(keys(var.env)) : "${k}=${var.env[k]}\n"])
      },
    ],
    local.dropin,
    var.files,
  )
  packages = concat(["curl", "ca-certificates"], var.packages)
  start    = ["sysctl -q -p /etc/sysctl.d/60-celeiro.conf", "systemctl daemon-reload", "systemctl enable --now celeiro"]

  config = merge(var.hostname == null ? {} : { hostname = var.hostname, preserve_hostname = false }, {
    ssh_authorized_keys = var.ssh_authorized_keys
    users = ["default", {
      name           = "celeiro"
      system         = true
      shell          = "/usr/sbin/nologin"
      homedir        = "/var/lib/celeiro"
      no_create_home = true
    }]
    packages    = local.packages
    write_files = local.files_all
    runcmd = concat(
      ["/usr/local/sbin/celeiro-install"],
      var.before_start,
      local.start,
    )
  })

  # Every boot: files rewritten, the release installed when there is none.
  script = join("\n", concat(
    [
      "#!/bin/bash",
      "set -euo pipefail",
      "id celeiro >/dev/null 2>&1 || useradd --system --home-dir /var/lib/celeiro --no-create-home --shell /usr/sbin/nologin celeiro",
      "dpkg -s ${join(" ", local.packages)} >/dev/null 2>&1 || { apt-get update -q; DEBIAN_FRONTEND=noninteractive apt-get install -yq ${join(" ", local.packages)}; }",
    ],
    flatten([for f in local.files_all : [
      "install -d \"$(dirname '${f.path}')\"",
      "base64 -d > '${f.path}' <<'EOF'\n${base64encode(f.content)}\nEOF",
      "chmod ${f.permissions} '${f.path}'",
    ]]),
    ["/usr/local/sbin/celeiro-install"],
    var.before_start,
    local.start,
    [""],
  ))
}

output "script" {
  description = "The same, as a bash script safe to run at every boot."
  value       = local.script
}

output "user_data" {
  description = "The cloud-config, as text."
  value       = "#cloud-config\n${yamlencode(local.config)}"
}
