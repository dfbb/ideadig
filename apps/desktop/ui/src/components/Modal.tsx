import { useLayoutEffect, useRef, type ReactNode } from "react";

interface ModalProps {
  labelledBy: string;
  onDismiss: () => void;
  dismissOnBackdrop?: boolean;
  children: ReactNode;
}

export function Modal({ labelledBy, onDismiss, dismissOnBackdrop, children }: ModalProps) {
  const ref = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = ref.current!;
    const trigger = document.activeElement;
    dialog.showModal();
    return () => {
      dialog.close();
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus({ preventScroll: true });
    };
  }, []);

  return (
    <dialog
      ref={ref}
      aria-modal="true"
      aria-labelledby={labelledBy}
      className="app-modal"
      onCancel={(e) => { e.preventDefault(); onDismiss(); }}
      onClick={(e) => { if (dismissOnBackdrop && e.target === e.currentTarget) onDismiss(); }}
    >
      {children}
    </dialog>
  );
}
