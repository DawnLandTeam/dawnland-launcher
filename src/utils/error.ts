import i18n from '../i18n';

export function getErrorMessage(err: unknown): string {
  if (!err) return "Unknown error";

  let msg = "";
  if (typeof err === "object") {
    const anyErr = err as { code?: string; message?: unknown; data?: unknown };
    if (anyErr.code === "MD5_MISMATCH") {
      return (i18n.global.t as any)('errors.md5Mismatch');
    }
    if (anyErr.code === "UPDATE_VERSION_NOT_NEWER") {
      return i18n.global.t('errors.updateVersionNotNewer');
    }
    if (anyErr.code === "MICROSOFT_REAUTH_REQUIRED") {
      return (i18n.global.t as any)('errors.microsoftReauthRequired', '微软账号已过期，请重新登录。');
    }
    if (anyErr.code === "INVALID_IMAGE_FORMAT") {
      return i18n.global.t('errors.invalidImageFormat');
    }
    if (anyErr.code === "IMAGE_TOO_LARGE") {
      return i18n.global.t('errors.imageTooLarge');
    }
    if (anyErr.code === "IMAGE_DIMENSIONS_TOO_LARGE") {
      return i18n.global.t('errors.imageDimensionsTooLarge');
    }
    if (typeof anyErr.message === "string" && anyErr.message) {
      msg = anyErr.message;
    } else if (typeof anyErr.data === "string" && anyErr.data) {
      msg = anyErr.data;
    }
  } else if (typeof err === "string") {
    msg = err;
  } else if (typeof err === "number" || typeof err === "boolean" || typeof err === "bigint") {
    msg = String(err);
  } else if (typeof err === "symbol") {
    msg = err.toString();
  }

  if (msg === "MICROSOFT_REAUTH_REQUIRED") {
    return (i18n.global.t as any)('errors.microsoftReauthRequired', '微软账号身份已过期，请重新登录。');
  }

  if (msg.startsWith("Database error: CONFLICTING_TASK:")) {
    const taskName = msg.replace("Database error: CONFLICTING_TASK:", "").trim();
    return (i18n.global.t as any)('errors.conflictingTask', { taskName });
  }
  
  if (msg.includes("Failed to write launcher settings") && msg.includes("os error 5")) {
    return (i18n.global.t as any)('errors.settingsAccessDenied');
  }
  if (msg.startsWith("Instance with name '") && msg.includes("' already exists")) {
    const instanceName = msg.split("'")[1];
    return (i18n.global.t as any)('errors.instanceExists', { instanceName });
  }


  return msg || "Unknown error";
}
