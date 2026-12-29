import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./index.css";
import { I18nProvider } from "./i18n";
import App from "./App";
import RssWidgetApp from "./widget/RssWidgetApp";

const isWidgetWindow =
  new URLSearchParams(window.location.search).get("window") === "widget";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <I18nProvider>{isWidgetWindow ? <RssWidgetApp /> : <App />}</I18nProvider>
  </StrictMode>
);
