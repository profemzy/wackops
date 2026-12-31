import { useId } from 'react';

interface BrandMarkProps {
  size?: number;
  variant?: 'emblem' | 'tile';
}

export function BrandMark({ size = 24, variant = 'emblem' }: BrandMarkProps) {
  const uid = useId();
  const tileId = `${uid}-tile`;
  const ringId = `${uid}-ring`;

  if (variant === 'tile') {
    return (
      <svg
        xmlns="http://www.w3.org/2000/svg"
        viewBox="0 0 64 64"
        width={size}
        height={size}
        aria-hidden="true"
        style={{ flexShrink: 0 }}
      >
        <defs>
          <linearGradient id={tileId} x1="8" y1="4" x2="56" y2="60" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stopColor="#192132" />
            <stop offset="100%" stopColor="#0B0E14" />
          </linearGradient>
          <linearGradient id={ringId} x1="12" y1="10" x2="52" y2="54" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stopColor="#F43F5E" />
            <stop offset="100%" stopColor="#BE123C" />
          </linearGradient>
        </defs>
        <rect x="4" y="4" width="56" height="56" rx="14" fill={`url(#${tileId})`} stroke="#2A3448" strokeWidth="1.5" />
        <rect x="5.25" y="5.25" width="53.5" height="53.5" rx="12.75" fill="none" stroke="#FFFFFF" strokeOpacity="0.08" strokeWidth="0.9" />
        <circle cx="32" cy="32" r="20.5" fill="#0E131D" stroke={`url(#${ringId})`} strokeWidth="3.2" />
        <polygon points="32,14 48,32 32,32" fill="#F43F5E" />
        <polygon points="32,14 16,32 32,32" fill="#E11D48" />
        <polygon points="16,32 32,50 32,32" fill="#BE123C" />
        <polygon points="48,32 32,50 32,32" fill="#9F1239" />
        <circle cx="32" cy="32" r="5.2" fill="#F8FAFC" />
      </svg>
    );
  }

  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 64 64"
      width={size}
      height={size}
      aria-hidden="true"
      style={{ flexShrink: 0 }}
    >
      <defs>
        <linearGradient id={ringId} x1="8" y1="6" x2="56" y2="58" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#F43F5E" />
          <stop offset="100%" stopColor="#BE123C" />
        </linearGradient>
      </defs>
      <circle cx="32" cy="32" r="26.5" fill="#0E131D" stroke={`url(#${ringId})`} strokeWidth="3.5" />
      <polygon points="32,11 49.5,32 32,32" fill="#F43F5E" />
      <polygon points="32,11 14.5,32 32,32" fill="#E11D48" />
      <polygon points="14.5,32 32,53 32,32" fill="#BE123C" />
      <polygon points="49.5,32 32,53 32,32" fill="#9F1239" />
      <circle cx="32" cy="32" r="5.2" fill="#F8FAFC" />
    </svg>
  );
}
