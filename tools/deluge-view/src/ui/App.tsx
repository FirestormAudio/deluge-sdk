import { useMemo } from "preact/hooks";
import type { Session } from "../session";
import { Ui } from "./state";
import { TimelinePane } from "./TimelinePane";

const noneDimmed = () => () => false;
const noHits = () => [];

/** The debug view: a timeline on top and a log below, linked by one cursor; levels and stats in a drawer. */
export function App({ session }: { session: Session }) {
  const ui = useMemo(() => new Ui(session), [session]);
  return (
    <main class="view" data-build={session.hello.value?.build_id ?? ""}>
      <TimelinePane ui={ui} dimmed={noneDimmed} hits={noHits} />
    </main>
  );
}
