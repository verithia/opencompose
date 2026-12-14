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
  "clipEditor.scope": ["Edit scope", "编辑范围", "編輯範圍", "編集範囲", "Ámbito de edición"],
  "clipEditor.linked": ["All {n} placements", "全部 {n} 处", "全部 {n} 處", "全 {n} 配置", "Las {n} instancias"],
  "clipEditor.insert": ["Insert note", "插入音符", "插入音符", "音符を挿入", "Insertar nota"],
  "clipEditor.deleteEvent": ["Delete event", "删除整个事件", "刪除整個事件", "イベントを削除", "Eliminar evento"],
  "clipEditor.pitch": ["MIDI pitch", "MIDI 音高", "MIDI 音高", "MIDI 音高", "Altura MIDI"],
  "clipEditor.pad": ["Pad", "鼓垫", "鼓墊", "パッド", "Pad"],
  "clipEditor.gate": ["Gate", "时值", "時值", "音長", "Duración"],
  "clipEditor.chord": ["Pitch or pad affects one member. Timing, velocity and deletion affect all {n}.", "音高或鼓垫仅更改单个音。位置、时值、力度和删除影响全部 {n} 个音。", "音高或鼓墊僅變更單個音。位置、時值、力度和刪除影響全部 {n} 個音。", "音高とパッドは選択音のみ。位置、音長、ベロシティ、削除は全 {n} 音に適用されます。", "La altura o el pad cambia un miembro. El tiempo, la velocidad y la eliminación afectan a los {n}."],
  "clipEditor.localStart": ["Clip position", "片段内位置", "片段內位置", "クリップ内の位置", "Posición en el clip"],
  "clipEditor.channel": ["MIDI channel", "MIDI 通道", "MIDI 通道", "MIDI チャンネル", "Canal MIDI"],
  "clipEditor.outputs": ["{n} outputs", "{n} 个输出", "{n} 個輸出", "{n} 出力", "{n} salidas"],
  "clipEditor.output": ["Audio output", "音频输出", "音訊輸出", "オーディオ出力", "Salida de audio"],
  "clipEditor.main": ["Main", "主输出", "主輸出", "メイン", "Principal"],
  "clipEditor.routes": ["Routes", "路由", "路由", "ルーティング", "Rutas"],
  "clipEditor.timeOut": ["Zoom out in time · Ctrl/⌘ + scroll", "缩小时间轴 · Ctrl/⌘ + 滚轮", "縮小時間軸 · Ctrl/⌘ + 滾輪", "時間軸を縮小 · Ctrl/⌘ + スクロール", "Alejar en el tiempo · Ctrl/⌘ + rueda"],
  "clipEditor.timeIn": ["Zoom in on time · Ctrl/⌘ + scroll", "放大时间轴 · Ctrl/⌘ + 滚轮", "放大時間軸 · Ctrl/⌘ + 滾輪", "時間軸を拡大 · Ctrl/⌘ + スクロール", "Acercar en el tiempo · Ctrl/⌘ + rueda"],
  "clipEditor.fit": ["Fit clip to roll width", "横向显示完整片段", "橫向顯示完整片段", "クリップをロール幅に合わせる", "Ajustar el clip al ancho del editor"],
  "clipEditor.rowOut": ["Decrease row height · Alt + scroll", "减小行高 · Alt + 滚轮", "減小行高 · Alt + 滾輪", "行の高さを下げる · Alt + スクロール", "Reducir altura de fila · Alt + rueda"],
  "clipEditor.rowIn": ["Increase row height · Alt + scroll", "增大行高 · Alt + 滚轮", "增大行高 · Alt + 滾輪", "行の高さを上げる · Alt + スクロール", "Aumentar altura de fila · Alt + rueda"],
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
