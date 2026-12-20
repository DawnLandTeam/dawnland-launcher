import { createApp } from "vue";
import App from "./App.vue";
import router from "./router";
import i18n from "./i18n";
import { safeHtml } from "./directives/safeHtml";
import "./style.css";

import { shouldBlockWebviewShortcut } from "./utils/webviewShortcuts";

if (import.meta.env.PROD) {
  // Disable right-click context menu globally
  document.addEventListener("contextmenu", (e) => e.preventDefault());

  // Disable common webview shortcuts (DevTools, Search, Print, Reload, History Nav, etc.)
  document.addEventListener("keydown", (e) => {
    if (shouldBlockWebviewShortcut(e)) {
      e.preventDefault();
    }
  });
}

import { trackEvent } from "./utils/analytics";
import { createLogger } from "./utils/logger";

const logger = createLogger("Global");

const app = createApp(App);

app.config.errorHandler = (err, _instance, info) => {
  logger.error(`Vue error (${info}):`, err);
};

globalThis.addEventListener("error", (event) => {
  logger.error("Uncaught window error:", event.error ?? event.message);
});

globalThis.addEventListener("unhandledrejection", (event) => {
  logger.error("Unhandled promise rejection:", event.reason);
});

app.use(router);
app.use(i18n);
app.directive('safe-html', safeHtml);
app.mount("#app");

trackEvent("App Started").catch((err) => {
  logger.warn("Failed to track App Started event:", err);
});