import type React from "react"
import { CircleCheckIcon, InfoIcon, Loader2Icon, OctagonXIcon, TriangleAlertIcon } from "lucide-react"
import { Toaster as Sonner, type ToasterProps } from "sonner"
import { resolvedTheme, storedTheme } from "@/theme"

const Toaster = ({ ...props }: ToasterProps) => {
  const theme = resolvedTheme(storedTheme())

  return (
    <Sonner
      {...props}
      theme={theme}
      className="toaster group"
      position="bottom-right"
      offset={16}
      toastOptions={{ className: "rounded-xl shadow-(--shadow-float)" }}
      icons={{
        success: <CircleCheckIcon className="size-4" />,
        info: <InfoIcon className="size-4" />,
        warning: <TriangleAlertIcon className="size-4" />,
        error: <OctagonXIcon className="size-4" />,
        loading: <Loader2Icon className="size-4 animate-spin" />,
      }}
      style={
        {
          "--normal-bg": "var(--popover)",
          "--normal-text": "var(--popover-foreground)",
          "--normal-border": "var(--border)",
          "--border-radius": "var(--radius)",
        } as React.CSSProperties
      }
    />
  )
}

export { Toaster }
