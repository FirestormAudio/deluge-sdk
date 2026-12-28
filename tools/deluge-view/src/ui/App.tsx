import { useEffect, useMemo } from "preact/hooks";
import type { Session } from "../session";
import { Drawer } from "./Drawer";
import { FaultBanner } from "./FaultBanner";
import { FilterBar } from "./FilterBar";
import { Log } from "./Log";
import { Ui } from "./state";
import { TimelinePane } from "./TimelinePane";
import { TopBar } from "./TopBar";

/** The debug view: a timeline on top and a log below, linked by one cursor; levels and stats in a drawer. */
export function App({ session }: { session: Session }) {
  const ui = useMemo(() => new Ui(session), [session]);
  useEffect(() => () => ui.dispose(), [ui]);
  ui.logVersion.value;
  return (
    <main class="view" data-build={session.hello.value?.build_id ?? ""}>
      <TopBar ui={ui} />
      <FaultBanner ui={ui} />
      <TimelinePane ui={ui} />
      <FilterBar ui={ui} hits={ui.log.rows().length} />
      <Log ui={ui} />
      <Drawer ui={ui} />
    </main>
  );
}
