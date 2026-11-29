// The icon of a path, a tool or a state: icons stand where words would. Each is drawn once, in `Icons.svelte`,
// and shown by its name wherever it stands.

import ArrowDown from "@lucide/svelte/icons/arrow-down";
import ArrowRight from "@lucide/svelte/icons/arrow-right";
import ArrowUp from "@lucide/svelte/icons/arrow-up";
import Bot from "@lucide/svelte/icons/bot";
import Brain from "@lucide/svelte/icons/brain";
import Check from "@lucide/svelte/icons/check";
import ChevronRight from "@lucide/svelte/icons/chevron-right";
import Circle from "@lucide/svelte/icons/circle";
import CircleAlert from "@lucide/svelte/icons/circle-alert";
import CircleCheck from "@lucide/svelte/icons/circle-check";
import CircleDot from "@lucide/svelte/icons/circle-dot";
import CircleQuestionMark from "@lucide/svelte/icons/circle-question-mark";
import Clock from "@lucide/svelte/icons/clock";
import CornerDownRight from "@lucide/svelte/icons/corner-down-right";
import Eraser from "@lucide/svelte/icons/eraser";
import FileText from "@lucide/svelte/icons/file-text";
import Folder from "@lucide/svelte/icons/folder";
import Globe from "@lucide/svelte/icons/globe";
import HatGlasses from "@lucide/svelte/icons/hat-glasses";
import List from "@lucide/svelte/icons/list";
import LoaderCircle from "@lucide/svelte/icons/loader-circle";
import LogOut from "@lucide/svelte/icons/log-out";
import Mail from "@lucide/svelte/icons/mail";
import MessageCircle from "@lucide/svelte/icons/message-circle";
import Mic from "@lucide/svelte/icons/mic";
import NotebookPen from "@lucide/svelte/icons/notebook-pen";
import Paperclip from "@lucide/svelte/icons/paperclip";
import Search from "@lucide/svelte/icons/search";
import Send from "@lucide/svelte/icons/send";
import Settings from "@lucide/svelte/icons/settings";
import Terminal from "@lucide/svelte/icons/terminal";
import WifiOff from "@lucide/svelte/icons/wifi-off";
import Wrench from "@lucide/svelte/icons/wrench";
import X from "@lucide/svelte/icons/x";

/** Every icon the page shows, by the name a place shows it under: `<use href="#i-name" />`. */
export const ICONS = {
  alert: CircleAlert,
  asked: CircleQuestionMark,
  attach: Paperclip,
  bot: Bot,
  check: Check,
  clock: Clock,
  down: ArrowDown,
  eraser: Eraser,
  file: FileText,
  folder: Folder,
  globe: Globe,
  incognito: HatGlasses,
  list: List,
  lock: LogOut,
  mail: Mail,
  message: MessageCircle,
  mic: Mic,
  more: ChevronRight,
  note: NotebookPen,
  offline: WifiOff,
  quote: CornerDownRight,
  right: ArrowRight,
  search: Search,
  send: Send,
  settings: Settings,
  "step-done": CircleCheck,
  "step-now": CircleDot,
  "step-next": Circle,
  terminal: Terminal,
  thought: Brain,
  up: ArrowUp,
  wait: LoaderCircle,
  wrench: Wrench,
  x: X,
};

type Name = keyof typeof ICONS;

const PATHS: Record<string, Name> = { cli: "terminal", webui: "globe", telegram: "send", voice: "mic", mail: "mail" };
const TOOLS: Record<string, Name> = {
  read: "file",
  ls: "folder",
  grep: "search",
  note: "note",
  forget: "eraser",
  spawn: "bot",
  message: "send",
  ps: "list",
  kill: "x",
};
const STEPS: Record<string, Name> = { pending: "step-next", in_progress: "step-now", completed: "step-done" };

/** The channel of a route such as `telegram:dm`. */
export const channel = (route: string) => route.split(":", 1)[0] ?? route;
export const path = (route: string): Name => PATHS[channel(route)] ?? "message";
export const tool = (name: string): Name => TOOLS[name] ?? "wrench";
export const step = (status: string): Name => STEPS[status] ?? "step-next";
