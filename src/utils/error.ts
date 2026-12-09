import i18n from '../i18n';

const translate = i18n.global.t as unknown as (
  key: string,
  param?: string | Record<string, unknown>,
) => string;

const STATIC_ERROR_CODE_KEYS: Record<string, string> = {
  MD5_MISMATCH: 'errors.md5Mismatch',
  UPDATE_VERSION_NOT_NEWER: 'errors.updateVersionNotNewer',
  INVALID_IMAGE_FORMAT: 'errors.invalidImageFormat',
  IMAGE_TOO_LARGE: 'errors.imageTooLarge',
  IMAGE_DIMENSIONS_TOO_LARGE: 'errors.imageDimensionsTooLarge',
  INSTANCE_INSTALL_FAILED: 'errors.instanceInstallFailed',
};

function translateErrorCode(code: string): string | null {
  if (code === 'MICROSOFT_REAUTH_REQUIRED') {
    return translate('errors.microsoftReauthRequired', '微软账号已过期，请重新登录。');
  }
  const translationKey = STATIC_ERROR_CODE_KEYS[code];
  return translationKey ? translate(translationKey) : null;
}

function extractObjectMessage(objErr: { message?: unknown; data?: unknown }): string {
  if (typeof objErr.message === 'string' && objErr.message) {
    return objErr.message;
  }
  if (typeof objErr.data === 'string' && objErr.data) {
    return objErr.data;
  }
  return '';
}

function extractRawErrorMessage(err: unknown): { code?: string; message: string } {
  if (typeof err === 'object' && err !== null) {
    const objErr = err as { code?: unknown; message?: unknown; data?: unknown };
    return {
      code: typeof objErr.code === 'string' ? objErr.code : undefined,
      message: extractObjectMessage(objErr),
    };
  }
  if (typeof err === 'string') {
    return { message: err };
  }
  if (typeof err === 'number' || typeof err === 'boolean' || typeof err === 'bigint') {
    return { message: String(err) };
  }
  if (typeof err === 'symbol') {
    return { message: err.toString() };
  }
  return { message: '' };
}

function translateKnownMessagePattern(msg: string): string | null {
  if (msg === 'MICROSOFT_REAUTH_REQUIRED') {
    return translate('errors.microsoftReauthRequired', '微软账号身份已过期，请重新登录。');
  }
  if (msg.startsWith('Database error: CONFLICTING_TASK:')) {
    const taskName = msg.replace('Database error: CONFLICTING_TASK:', '').trim();
    return translate('errors.conflictingTask', { taskName });
  }
  if (msg.includes('Failed to write launcher settings') && msg.includes('os error 5')) {
    return translate('errors.settingsAccessDenied');
  }
  if (msg === 'INSTANCE_INSTALL_FAILED' || msg.includes('INSTANCE_INSTALL_FAILED')) {
    return translate('errors.instanceInstallFailed');
  }
  if (msg.startsWith("Instance with name '") && msg.includes("' already exists")) {
    const instanceName = msg.split("'")[1];
    return translate('errors.instanceExists', { instanceName });
  }
  return null;
}

export function getErrorMessage(err: unknown): string {
  if (!err) return 'Unknown error';

  const { code, message } = extractRawErrorMessage(err);
  if (code) {
    const translated = translateErrorCode(code);
    if (translated) return translated;
  }

  const patternMessage = translateKnownMessagePattern(message);
  if (patternMessage) return patternMessage;

  return message || 'Unknown error';
}
