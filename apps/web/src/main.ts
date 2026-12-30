import { mount } from "svelte";
import "@fontsource-variable/bricolage-grotesque";
import "@fontsource/instrument-sans/400.css";
import "@fontsource/instrument-sans/500.css";
import "@fontsource/instrument-sans/600.css";
import "@fontsource/jetbrains-mono/400.css";
import "@fontsource/jetbrains-mono/500.css";
import App from "./App.svelte";
import "./app.css";
import "./mockup.css";
import "./redesign.css";

const app = mount(App, { target: document.getElementById("app")! });

export default app;
