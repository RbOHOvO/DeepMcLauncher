//! Share dynamic shell overlay imports between navigation intent and idle warming.
import { preloadable } from "@/components/preloadable";

export const CrashDiagnosisCard = preloadable(() => import("./CrashDiagnosisCard"));
export const CloseGuardModal = preloadable(async () => ({
  default: (await import("./CloseGuardModal")).CloseGuardModal,
}));
export const FirstRunWizard = preloadable(async () => ({
  default: (await import("./FirstRunWizard")).FirstRunWizard,
}));
export const L3ApprovalModal = preloadable(async () => ({
  default: (await import("./L3ApprovalModal")).L3ApprovalModal,
}));
export const AccountPopover = preloadable(async () => ({
  default: (await import("./AccountPopover")).AccountPopover,
}));
