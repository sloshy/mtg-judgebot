// The admin pages' state, as ../providers.tsx is the public page's.

import type { JSX } from "@solidjs/web";
import { createRouter, RouterContext } from "../router";
import { createTheme, ThemeContext } from "../theme";
import { createWebRatings, WebRatingsContext } from "../webRatings";
import { AdminSessionContext, createAdminSession } from "./session";

export function AdminProviders(props: { children: JSX.Element }) {
  // First, so the chosen theme is on <html> before anything is drawn.
  const theme = createTheme();
  const router = createRouter();
  const session = createAdminSession();
  return (
    <ThemeContext value={theme}>
      <RouterContext value={router}>
        <AdminSessionContext value={session}>
          <WebRatingsContext value={createWebRatings()}>{props.children}</WebRatingsContext>
        </AdminSessionContext>
      </RouterContext>
    </ThemeContext>
  );
}
