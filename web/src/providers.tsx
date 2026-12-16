// The public page's state: each store is made once, here, and read with
// `useContext`. What one store needs from another is an argument.

import type { JSX } from "@solidjs/web";
import { createFeedView, FeedViewContext } from "./feedView";
import { createPage, PageContext } from "./page";
import { createReplies, RepliesContext } from "./replies";
import { createRouter, RouterContext } from "./router";
import { createTheme, ThemeContext } from "./theme";
import { createWebRatings, WebRatingsContext } from "./webRatings";

export function PublicProviders(props: { children: JSX.Element }) {
  // First, so the chosen theme is on <html> before anything is drawn.
  const theme = createTheme();
  const router = createRouter();
  const page = createPage();
  const replies = createReplies(() => page.instance()?.reply_depth ?? 1, router);
  return (
    <ThemeContext value={theme}>
      <RouterContext value={router}>
        <PageContext value={page}>
          <RepliesContext value={replies}>
            <WebRatingsContext value={createWebRatings()}>
              <FeedViewContext value={createFeedView()}>{props.children}</FeedViewContext>
            </WebRatingsContext>
          </RepliesContext>
        </PageContext>
      </RouterContext>
    </ThemeContext>
  );
}
