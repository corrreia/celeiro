# terraform test: the module has no provider, so these apply for real.

run "nothing_by_default" {
  command = apply
  assert {
    condition     = length(output.env) == 0 && output.setup_url == null
    error_message = "no hostname: nothing is installed and there is no link"
  }
}

run "a_dashboard" {
  command = apply
  variables {
    dashboard_host = "dash.example.com"
  }
  assert {
    condition     = output.env.CELEIRO_DASH_HOST == "dash.example.com" && !contains(keys(output.env), "CELEIRO_API_HOST")
    error_message = "the nodes are told the dashboard's hostname"
  }
  assert {
    condition     = startswith(nonsensitive(output.setup_url), "https://dash.example.com/setup#token=")
    error_message = "the link is on the dashboard's hostname"
  }
  assert {
    condition     = output.env.CELEIRO_SETUP_TOKEN_SHA256 == sha256(split("=", nonsensitive(output.setup_url))[1])
    error_message = "the nodes get the hash of the link's token"
  }
}

run "the_token_is_kept" {
  command = apply
  variables {
    dashboard_host = "dash.example.com"
    api_host       = "api.example.com"
  }
  assert {
    condition     = output.env.CELEIRO_SETUP_TOKEN_SHA256 == run.a_dashboard.env.CELEIRO_SETUP_TOKEN_SHA256
    error_message = "a second apply keeps the token"
  }
  assert {
    condition     = output.env.CELEIRO_API_HOST == "api.example.com"
    error_message = "the API's own hostname"
  }
}

run "hostnames_only" {
  command = plan
  variables {
    dashboard_host = "https://dash.example.com"
  }
  expect_failures = [var.dashboard_host]
}
