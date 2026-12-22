import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./index.css";
import App from "./App";
import RssWidgetApp from "./widget/RssWidgetApp";

const isWidgetWindow =
  new URLSearchParams(window.location.search).get("window") === "widget";

createRoot(document.getElementById("root")!).render(
  <StrictMode>{isWidgetWindow ? <RssWidgetApp /> : <App />}</StrictMode>
);
