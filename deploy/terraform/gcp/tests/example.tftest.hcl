# terraform test: plans the example against a mocked Google Cloud, no account needed.

mock_provider "google" {
  mock_data "google_client_config" {
    defaults = { region = "europe-west1", project = "my-project" }
  }
}

run "plans" {
  command = plan
  variables {
    project     = "my-project"
    bucket_name = "my-celeiro"
  }
  assert {
    condition     = google_compute_subnetwork.this.private_ip_google_access && output.bucket == "gs://my-celeiro"
    error_message = "a subnetwork with Private Google Access, and the bucket"
  }
}
