// A page for diagnostics.spec.ts alone: a memo that writes a signal, which
// Solid's dev build answers by throwing a diagnostic, inside a boundary that
// catches it. `?fallback=element` gives the boundary an element instead of a
// function, which makes Solid print the error it caught.

import { render } from "@solidjs/web";
import { createMemo, createSignal, Errored } from "solid-js";

function Writes() {
  const [, setCount] = createSignal(0);
  const broken = createMemo(() => {
    setCount(1);
    return "never shown";
  });
  return <p>{broken()}</p>;
}

const root = document.getElementById("root");
const element = new URLSearchParams(window.location.search).get("fallback") === "element";
if (root) {
  render(
    () => (
      <Errored fallback={element ? <p>caught</p> : () => <p>caught</p>}>
        <Writes />
      </Errored>
    ),
    root,
  );
}
