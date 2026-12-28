import type { Session } from "../session";

/** The debug view: a timeline on top and a log below, linked by one cursor; levels and stats in a drawer. */
export function App({ session }: { session: Session }) {
  return <main class="view" data-build={session.hello.value?.build_id ?? ""} />;
}
