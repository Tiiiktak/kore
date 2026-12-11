import * as React from "react"
import { cn } from "cn"

function Input({ className, type, ...props }: React.ComponentProps<"input">) {
  return (
    <input
      type={type}
      data-slot="input"
      className={cn(
        "h-9 w-full min-w-0 rounded-[11px] border border-border/70 bg-foreground/[0.03] px-3 py-1.5 text-base text-foreground transition-colors outline-none file:inline-flex file:h-6 file:border-0 file:bg-transparent file:text-sm file:font-medium file:text-foreground placeholder:text-muted-foreground/65 hover:border-border focus-visible:border-foreground/30 focus-visible:bg-background/80 focus-visible:ring-2 focus-visible:ring-foreground/10 disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-45 md:text-[13px] dark:border-white/[0.09] dark:bg-white/[0.035] dark:hover:border-white/[0.15] dark:focus-visible:border-white/[0.25] dark:focus-visible:bg-white/[0.05]",
        className
      )}
      {...props}
    />
  )
}

export { Input }
