# How every celeiro node is set up, whatever the cloud: the binaries from a
# release, deploy/celeiro.service, /etc/celeiro/env, and the cloud's own
# files and steps before celeiro starts. As a cloud-config (`user_data`), or
# as a script run at every boot (`script`) where the image has no cloud-init.

terraform {
  required_version = ">= 1.9"
}

variable "celeiro_version" {
  description = "A release tag without the v: the GitHub release's binaries."
  type        = string
  default     = null
}

variable "release_url" {
  description = "Instead: a base URL holding celeiro-linux-<amd64|arm64>.tar.gz and its .sha256."
  type        = string
  default     = null
  validation {
    condition     = var.release_url != null || var.celeiro_version != null
    error_message = "Set celeiro_version or release_url."
  }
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
  release_url = var.release_url != null ? var.release_url : "https://github.com/corrreia/celeiro/releases/download/v${var.celeiro_version}"
  install     = <<-SH
    #!/bin/sh
    # celeiro-install <base url>: the release for this machine, checked.
    set -eu
    f="celeiro-linux-$(dpkg --print-architecture).tar.gz"
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    cd "$tmp"
    curl -fsSLo "$f" "$1/$f"
    curl -fsSLo "$f.sha256" "$1/$f.sha256"
    sha256sum -c "$f.sha256"
    tar xzf "$f"
    install -m 0755 celeiro workerd /usr/local/bin/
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
  start    = ["systemctl daemon-reload", "systemctl enable --now celeiro"]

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
      [["/usr/local/sbin/celeiro-install", local.release_url]],
      var.before_start,
      local.start,
    )
  })

  # Every boot: files rewritten, the release installed when it changed.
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
    [
      "if [ \"$(cat /var/lib/celeiro-release 2>/dev/null)\" != '${local.release_url}' ]; then",
      "  /usr/local/sbin/celeiro-install '${local.release_url}'",
      "  echo '${local.release_url}' > /var/lib/celeiro-release",
      "fi",
    ],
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
