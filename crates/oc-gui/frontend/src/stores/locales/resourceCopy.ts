/** Resource panel and sample access copy, in language chooser order. */
const rows = {
  "resources.title": ["Resources", "资源", "資源", "リソース", "Recursos"],
  "resources.toggle": ["Toggle Resources / Piano Roll", "开关资源／钢琴卷帘", "切換資源／鋼琴捲簾", "リソース／ピアノロールを切り替え", "Mostrar recursos o piano roll"],
  "resources.clips": ["Clips", "乐段", "樂段", "クリップ", "Clips"],
  "resources.providers": ["Providers", "来源", "來源", "提供元", "Proveedores"],
  "resources.projectSamples": ["Project samples", "工程采样", "專案取樣", "プロジェクトのサンプル", "Muestras del proyecto"],
  "resources.manageSoundFolders": ["Manage folders", "管理文件夹", "管理資料夾", "フォルダーを管理", "Gestionar carpetas"],
  "resources.emptySoundFolders": ["No audio files found in your sound folders.", "音色文件夹中未找到音频文件。", "音色資料夾中找不到音訊檔案。", "サウンドフォルダーにオーディオファイルがありません。", "No se encontraron archivos de audio en las carpetas de sonidos."],
  "resources.search": ["Search resources", "搜索资源", "搜尋資源", "リソースを検索", "Buscar recursos"],
  "resources.newClip": ["New clip", "新建乐段", "新增樂段", "新しいクリップ", "Nuevo clip"],
  "resources.noClips": ["No reusable clips found.", "未找到可复用的乐段。", "找不到可重複使用的樂段。", "再利用できるクリップがありません。", "No se encontraron clips reutilizables."],
  "resources.noProviders": ["No matching providers.", "未找到匹配的来源。", "找不到相符的來源。", "一致する提供元がありません。", "No hay proveedores que coincidan."],
  "resources.instrument": ["Instrument", "乐器", "樂器", "楽器", "Instrumento"],
  "resources.sample": ["Sample", "采样", "取樣", "サンプル", "Muestra"],
  "resources.automation": ["Automation", "自动化", "自動化", "オートメーション", "Automatización"],
  "resources.provider": ["Provider", "来源", "來源", "提供元", "Proveedor"],
  "resources.format": ["Format", "格式", "格式", "形式", "Formato"],
  "resources.license": ["License", "许可证", "授權", "ライセンス", "Licencia"],
  "resources.quarterNote": ["{count} quarter note", "{count} 个四分音符", "{count} 個四分音符", "{count} 四分音符", "{count} negra"],
  "resources.quarterNotes": ["{count} quarter notes", "{count} 个四分音符", "{count} 個四分音符", "{count} 四分音符", "{count} negras"],
  "resources.target": ["Target", "目标", "目標", "対象", "Destino"],
  "resources.track": ["Track", "轨道", "軌道", "トラック", "Pista"],
  "resources.newTrack": ["New track", "新建轨道", "新增軌道", "新しいトラック", "Nueva pista"],
  "resources.place": ["Place clip", "放置乐段", "放置樂段", "クリップを配置", "Colocar clip"],
  "resources.placeAtPlayhead": ["Place at playhead", "放置在播放头位置", "放置在播放頭位置", "再生ヘッド位置に配置", "Colocar en el cabezal de reproducción"],
  "resources.showInTimeline": ["Show in timeline", "在时间线中显示", "在時間軸中顯示", "タイムラインに表示", "Mostrar en la línea de tiempo"],
  "resources.stopPreview": ["Stop preview", "停止试听", "停止試聽", "プレビューを停止", "Detener la vista previa"],
  "resources.previewTargetHint": ["Plays {target}", "将播放：{target}", "將播放：{target}", "再生対象：{target}", "Reproduce: {target}"],
  "resources.searchProvider": ["Search this provider", "搜索此来源", "搜尋此來源", "この提供元を検索", "Buscar en este proveedor"],
  "resources.configureProvider": ["Open source settings", "打开来源设置", "開啟來源設定", "提供元の設定を開く", "Abrir ajustes de fuentes"],
  "resources.creating": ["Placing…", "正在放置…", "正在放置…", "配置中…", "Colocando…"],
  "resources.placeFailed": ["Could not place the clip. {message}", "无法放置乐段。{message}", "無法放置樂段。{message}", "クリップを配置できませんでした。{message}", "No se pudo colocar el clip. {message}"],
  "resources.loadFailed": ["Could not load resources. {message}", "无法加载资源。{message}", "無法載入資源。{message}", "リソースを読み込めませんでした。{message}", "No se pudieron cargar los recursos. {message}"],
  "resources.busLevel": ["{name} level", "{name} 电平", "{name} 電平", "{name} のレベル", "Nivel de {name}"],
  "resources.titleShortcut": ["Resources ({key})", "资源（{key}）", "資源（{key}）", "リソース（{key}）", "Recursos ({key})"],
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
    "Access to the project media folder was denied.", "无权访问工程媒体文件夹。", "沒有權限存取專案媒體資料夾。",
    "プロジェクトのメディアフォルダーへのアクセスが拒否されました。",
    "Se denegó el acceso a la carpeta multimedia del proyecto.",
  ],
  "sample.error.destinationUnavailable": [
    "Check that the project media folder is available.", "请检查工程媒体文件夹是否可用。", "請檢查專案媒體資料夾是否可用。",
    "プロジェクトのメディアフォルダーが利用できるか確認してください。",
    "Comprueba que la carpeta multimedia del proyecto esté disponible.",
  ],
  "sample.error.destinationTimeout": [
    "The project media folder did not respond in time.", "工程媒体文件夹响应超时。", "專案媒體資料夾回應逾時。",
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
