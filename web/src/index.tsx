/* @refresh reload */
// First of all: Solid's attribution engine, when a dev page asks for it,
// has to be on before any signal exists.
import "./dev-attribution";
import { render } from "@solidjs/web";
// First of the page's own, so the chosen theme is on <html> before anything draws.
import "./theme";
import App from "./App";
import { isAdminPath } from "./router";
import "./styles.css";

const root = document.getElementById("root");
if (root) {
  // The admin pages (served by the --admin listener only) are their own
  // chunk, loaded only there.
  if (isAdminPath(window.location.pathname)) {
    void import("./admin/Admin").then(({ default: Admin }) => render(() => <Admin />, root));
  } else {
    render(() => <App />, root);
  }
}
