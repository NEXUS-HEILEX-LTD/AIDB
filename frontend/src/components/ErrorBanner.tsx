import { AlertTriangle, X } from 'lucide-react';

/** A failed request's message, as the server sent it */
export function ErrorBanner({ error, onDismiss }: { error: unknown; onDismiss?: () => void }) {
  if (!error) return null;
  const message = error instanceof Error ? error.message : String(error);
  return (
    <div className="error-banner" role="alert">
      <AlertTriangle size={16} />
      <span className="error-banner-message">{message}</span>
      {onDismiss && (
        <button className="btn-icon" onClick={onDismiss} title="Dismiss">
          <X size={14} />
        </button>
      )}
    </div>
  );
}
