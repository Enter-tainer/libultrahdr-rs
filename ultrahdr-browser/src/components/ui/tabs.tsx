import * as React from "react";
import { cn } from "../../lib/utils";

type TabsContextValue = {
  active: string;
  setActive: (val: string) => void;
};

const TabsContext = React.createContext<TabsContextValue | null>(null);

export function Tabs({
  defaultValue,
  value,
  onValueChange,
  children,
  className,
}: {
  defaultValue: string;
  value?: string;
  onValueChange?: (val: string) => void;
  children: React.ReactNode;
  className?: string;
}) {
  const [internalActive, setInternalActive] = React.useState(defaultValue);
  const active = value ?? internalActive;
  const setActive = React.useCallback(
    (val: string) => {
      if (value === undefined) setInternalActive(val);
      onValueChange?.(val);
    },
    [value, onValueChange],
  );
  return (
    <TabsContext.Provider value={{ active, setActive }}>
      <div className={cn("w-full", className)}>{children}</div>
    </TabsContext.Provider>
  );
}

export function TabsList({
  className,
  ...props
}: React.HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      className={cn(
        "inline-flex items-center rounded-lg bg-slate-900 p-1 text-sm font-medium",
        className,
      )}
      {...props}
    />
  );
}

export function TabsTrigger({
  value,
  className,
  children,
  onClick,
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & { value: string }) {
  const ctx = React.useContext(TabsContext);
  if (!ctx) throw new Error("TabsTrigger must be used within Tabs");
  const active = ctx.active === value;
  return (
    <button
      type="button"
      onClick={(e) => {
        ctx.setActive(value);
        onClick?.(e);
      }}
      className={cn(
        "inline-flex items-center rounded-md px-3 py-2 transition",
        active
          ? "bg-primary text-primary-foreground"
          : "text-slate-300 hover:bg-slate-800",
        className,
      )}
      {...props}
    >
      {children}
    </button>
  );
}

export function TabsContent({
  value,
  className,
  children,
}: React.HTMLAttributes<HTMLDivElement> & { value: string }) {
  const ctx = React.useContext(TabsContext);
  if (!ctx) throw new Error("TabsContent must be used within Tabs");
  if (ctx.active !== value) return null;
  return <div className={cn("pt-4", className)}>{children}</div>;
}
