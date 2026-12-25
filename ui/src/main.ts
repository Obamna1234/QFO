import { mount } from "svelte";
import App from "./App.svelte";
import "./app.css";
import { applyTheme, loadTheme } from "./lib/theme";

// Set the theme before the first paint.
applyTheme(loadTheme());

const target = document.getElementById("app");
if (!target) throw new Error("missing #app element");

async function start() {
  // Development screenshots only: a fake backend for running the interface
  // in a plain browser. `vite build` (mode "production") removes this branch
  // and the mock module is not part of the app.
  if (import.meta.env.MODE === "mock") {
    const { installMock } = await import("./mock/ipc");
    installMock();
  }
  mount(App, { target: target! });
}

void start();
