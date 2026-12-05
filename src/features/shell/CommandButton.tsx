import { useCommand, type CommandId } from "../../commands/table";

export function CommandButton({
  command,
  className,
  ariaLabel,
  children,
}: {
  command: CommandId;
  className: string;
  ariaLabel?: boolean;
  children: React.ReactNode;
}) {
  const { title, enabled, run } = useCommand(command);
  return (
    <button
      title={title}
      aria-label={ariaLabel ? title : undefined}
      disabled={!enabled}
      onClick={run}
      className={className}
    >
      {children}
    </button>
  );
}
