/** Columns follow the language chooser. */
const rows = {
  "clipEditor.title": ["Clip editor", "片段编辑器", "片段編輯器", "クリップエディター", "Editor de clips"],
  "clipEditor.empty": ["Select a clip on the timeline.", "在时间线上选择一个片段。", "在時間軸上選取片段。", "タイムラインでクリップを選択します。", "Selecciona un clip en la línea de tiempo."],
  "clipEditor.shared": ["Shared clip", "共享片段", "共用片段", "共有クリップ", "Clip compartido"],
  "clipEditor.single": ["This occurrence", "仅此处", "僅此處", "この配置のみ", "Solo esta instancia"],
  "clipEditor.uses": ["Placements · {n}", "放置次数 · {n}", "放置次數 · {n}", "配置数 · {n}", "Instancias · {n}"],
  "clipEditor.instrument": ["Instrument", "乐器", "樂器", "楽器", "Instrumento"],
  "clipEditor.instrumentCount": ["Instruments · {n}", "乐器 · {n}", "樂器 · {n}", "楽器 · {n}", "Instrumentos · {n}"],
  "clipEditor.preFx": ["PRE FX", "效果前", "效果前", "FX 前", "PRE FX"],
  "clipEditor.localStart": ["Clip position", "片段内位置", "片段內位置", "クリップ内の位置", "Posición en el clip"],
  "clipEditor.channel": ["MIDI channel", "MIDI 通道", "MIDI 通道", "MIDI チャンネル", "Canal MIDI"],
  "clipEditor.outputs": ["{n} outputs", "{n} 个输出", "{n} 個輸出", "{n} 出力", "{n} salidas"],
  "clipEditor.output": ["Audio output", "音频输出", "音訊輸出", "オーディオ出力", "Salida de audio"],
  "clipEditor.main": ["Main", "主输出", "主輸出", "メイン", "Principal"],
  "clipEditor.routes": ["Routes", "路由", "路由", "ルーティング", "Rutas"],
  "clipEditor.roll": ["Piano roll", "钢琴卷帘", "鋼琴捲簾", "ピアノロール", "Piano roll"],
  "clipEditor.drums": ["Drum roll", "鼓组卷帘", "鼓組捲簾", "ドラムロール", "Editor de batería"],
  "clipEditor.open": ["Open clip editor", "打开片段编辑器", "開啟片段編輯器", "クリップエディターを開く", "Abrir editor de clips"],
  "clipEditor.placed": ["Placed clips", "已放置的片段", "已放置的片段", "配置済みクリップ", "Clips colocados"],
  "clipEditor.noNotes": ["No notes or hits in this part.", "该声部没有音符或击打。", "此聲部沒有音符或敲擊。", "このパートにノートやヒットはありません。", "Esta parte no contiene notas ni golpes."],
  "clipEditor.disconnected": ["Disconnected", "未连接", "未連接", "未接続", "Sin conexión"],
  "clipEditor.default": ["Default", "默认", "預設", "既定", "Predeterminado"],
  "clipEditor.source": ["Clip content", "片段内容", "片段內容", "クリップの内容", "Contenido del clip"],
} as const satisfies Record<string, readonly [string, string, string, string, string]>;

const column = (index: number) => Object.fromEntries(
  Object.entries(rows).map(([key, values]) => [key, values[index]]),
) as Record<keyof typeof rows, string>;

export const clipEditorCopy = {
  en: column(0), "zh-Hans": column(1), "zh-Hant": column(2), ja: column(3), es: column(4),
};
