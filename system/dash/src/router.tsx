import { createRootRoute, createRoute, createRouter } from "@tanstack/react-router";
import { Empty, LayerCard } from "@cloudflare/kumo";
import { Body, Layout } from "./components/Layout";
import { AnalyticsDataset, AnalyticsEngine } from "./routes/Analytics";
import { BrowserRun } from "./routes/BrowserRun";
import { Containers } from "./routes/Containers";
import { Home } from "./routes/Home";
import { HyperdriveDetail, HyperdriveList } from "./routes/Hyperdrive";
import { MtlsCertificates } from "./routes/Mtls";
import { Nodes } from "./routes/Nodes";
import { ClusterSettings, GeneralSettings, ObservabilitySettings, UpdatesSettings } from "./routes/Settings";
import { BucketUsage, StoragePage } from "./routes/Storage";
import { System } from "./routes/System";
import { Users } from "./routes/Users";
import { WorkerDeployments, WorkerLayout, WorkerMetrics, WorkerOverview, WorkerSettings } from "./routes/Worker";
import { Workers } from "./routes/Workers";

const root = createRootRoute({
  component: Layout,
  notFoundComponent: () => (
    <Body>
      <LayerCard>
        <LayerCard.Primary>
          <Empty title="Page not found" description="There's nothing at this address." />
        </LayerCard.Primary>
      </LayerCard>
    </Body>
  ),
});

const r = () => root;
const worker = createRoute({ getParentRoute: r, path: "/workers/$name", component: WorkerLayout });
const w = () => worker;
const settings = createRoute({ getParentRoute: r, path: "/settings", component: ClusterSettings });
const s = () => settings;

const tree = root.addChildren([
  createRoute({ getParentRoute: r, path: "/", component: Home }),
  createRoute({ getParentRoute: r, path: "/workers", component: Workers }),
  worker.addChildren([
    createRoute({ getParentRoute: w, path: "/", component: WorkerOverview }),
    createRoute({ getParentRoute: w, path: "/metrics", component: WorkerMetrics }),
    createRoute({ getParentRoute: w, path: "/deployments", component: WorkerDeployments }),
    createRoute({ getParentRoute: w, path: "/settings", component: WorkerSettings }),
  ]),
  createRoute({ getParentRoute: r, path: "/containers", component: Containers }),
  createRoute({ getParentRoute: r, path: "/browser-run", component: BrowserRun }),
  createRoute({ getParentRoute: r, path: "/hyperdrive", component: HyperdriveList }),
  createRoute({ getParentRoute: r, path: "/hyperdrive/$id", component: HyperdriveDetail }),
  createRoute({ getParentRoute: r, path: "/analytics-engine", component: AnalyticsEngine }),
  createRoute({ getParentRoute: r, path: "/analytics-engine/$name", component: AnalyticsDataset }),
  createRoute({ getParentRoute: r, path: "/mtls", component: MtlsCertificates }),
  createRoute({ getParentRoute: r, path: "/durable-objects", component: () => <StoragePage kind="classes" /> }),
  createRoute({ getParentRoute: r, path: "/queues", component: () => <StoragePage kind="queues" /> }),
  createRoute({ getParentRoute: r, path: "/workflows", component: () => <StoragePage kind="workflows" /> }),
  createRoute({ getParentRoute: r, path: "/kv", component: () => <StoragePage kind="kv" /> }),
  createRoute({ getParentRoute: r, path: "/d1", component: () => <StoragePage kind="d1" /> }),
  createRoute({ getParentRoute: r, path: "/r2", component: () => <StoragePage kind="r2" /> }),
  createRoute({ getParentRoute: r, path: "/nodes", component: Nodes }),
  createRoute({ getParentRoute: r, path: "/storage", component: BucketUsage }),
  createRoute({ getParentRoute: r, path: "/system", component: System }),
  settings.addChildren([
    createRoute({ getParentRoute: s, path: "/", component: GeneralSettings }),
    createRoute({ getParentRoute: s, path: "/updates", component: UpdatesSettings }),
    createRoute({ getParentRoute: s, path: "/observability", component: ObservabilitySettings }),
    createRoute({ getParentRoute: s, path: "/users", component: Users }),
  ]),
]);

export const router = createRouter({ routeTree: tree, defaultPreload: "intent" });

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}
