/** Local sample access errors, in language chooser order. */
const rows = {
  "sample.error.sourceDenied": [
    "Access to the source sample was denied.", "无权读取原始采样。", "沒有權限讀取原始取樣。",
    "元のサンプルへのアクセスが拒否されました。", "Se denegó el acceso a la muestra original.",
  ],
  "sample.error.sourceUnavailable": [
    "Cannot read the source sample.", "无法读取原始采样。", "無法讀取原始取樣。",
    "元のサンプルを読み込めません。", "No se puede leer la muestra original.",
  ],
  "sample.error.sourceTimeout": [
    "Reading the source sample timed out.", "读取原始采样超时。", "讀取原始取樣逾時。",
    "元のサンプルの読み込みがタイムアウトしました。", "Se agotó el tiempo de lectura de la muestra original.",
  ],
  "sample.error.destinationDenied": [
    "Access to the project media folder was denied.", "无权访问工程媒体文件夹。", "沒有權限存取工程媒體資料夾。",
    "プロジェクトのメディアフォルダーへのアクセスが拒否されました。",
    "Se denegó el acceso a la carpeta multimedia del proyecto.",
  ],
  "sample.error.destinationUnavailable": [
    "Check that the project media folder is available.", "请检查工程媒体文件夹是否可用。", "請檢查工程媒體資料夾是否可用。",
    "プロジェクトのメディアフォルダーが利用できるか確認してください。",
    "Comprueba que la carpeta multimedia del proyecto esté disponible.",
  ],
  "sample.error.destinationTimeout": [
    "The project media folder did not respond in time.", "工程媒体文件夹响应超时。", "工程媒體資料夾回應逾時。",
    "プロジェクトのメディアフォルダーが時間内に応答しませんでした。",
    "La carpeta multimedia del proyecto no respondió a tiempo.",
  ],
} as const satisfies Record<string, readonly [string, string, string, string, string]>;

const column = (index: number) => Object.fromEntries(
  Object.entries(rows).map(([key, values]) => [key, values[index]]),
) as Record<keyof typeof rows, string>;

export const resourceCopy = {
  en: column(0), "zh-Hans": column(1), "zh-Hant": column(2), ja: column(3), es: column(4),
};
