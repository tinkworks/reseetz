import { Badge } from "@/components/ui/badge";

/** A probe/health status as a colored badge with a text label (never color alone). */
export function StatusBadge({ ok, label }: { ok: boolean; label: string }) {
	return (
		<Badge variant={ok ? "default" : "destructive"} data-status={ok ? "ok" : "failing"}>
			{label}
		</Badge>
	);
}
