import { useState } from 'react';
import { Check, AlertCircle, Wand2 } from 'lucide-react';
import { cn } from './ui';

export function JsonEditor({
  value,
  onChange,
  rows = 12,
  placeholder = '{}',
  readOnly = false,
}: {
  value: string;
  onChange: (next: string) => void;
  rows?: number;
  placeholder?: string;
  readOnly?: boolean;
}) {
  const [formatErr, setFormatErr] = useState<string | null>(null);

  let parseError: string | null = null;
  if (value.trim() !== '') {
    try {
      JSON.parse(value);
    } catch (e) {
      parseError = e instanceof Error ? e.message : 'Invalid JSON';
    }
  }

  const handleFormat = () => {
    try {
      const parsed = JSON.parse(value.trim() || '{}');
      onChange(JSON.stringify(parsed, null, 2));
      setFormatErr(null);
    } catch (e) {
      setFormatErr(e instanceof Error ? e.message : 'Invalid JSON');
    }
  };

  return (
    <div className="overflow-hidden rounded border border-[#2C3235] bg-[#111217]">
      <div className="flex items-center justify-between border-b border-[#2C3235] bg-[#181B1F] px-3 py-1.5 text-[11px]">
        <div className="flex items-center gap-1.5">
          {parseError ? (
            <span className="inline-flex items-center gap-1 text-[#FF6B7B]">
              <AlertCircle className="h-3.5 w-3.5" /> Invalid JSON
            </span>
          ) : (
            <span className="inline-flex items-center gap-1 text-[#73BF69]">
              <Check className="h-3.5 w-3.5" /> Valid JSON
            </span>
          )}
        </div>
        {!readOnly && (
          <button
            type="button"
            onClick={handleFormat}
            className="inline-flex items-center gap-1 rounded px-2 py-0.5 text-[#8E95A5] hover:bg-[#22252B] hover:text-[#F0F2F5] cursor-pointer"
          >
            <Wand2 className="h-3 w-3" /> Format
          </button>
        )}
      </div>
      <textarea
        value={value}
        onChange={(e) => {
          setFormatErr(null);
          onChange(e.target.value);
        }}
        rows={rows}
        readOnly={readOnly}
        spellCheck={false}
        placeholder={placeholder}
        className={cn(
          'w-full resize-y bg-[#111217] p-3 text-xs leading-relaxed text-[#CCCCDC] mono focus:outline-none',
          readOnly && 'text-[#9FA7B5]',
        )}
      />
      {(parseError || formatErr) && (
        <div className="border-t border-[#F2495C]/30 bg-[#F2495C]/10 px-3 py-1.5 text-[11px] text-[#FF6B7B] mono">
          {parseError ?? formatErr}
        </div>
      )}
    </div>
  );
}
