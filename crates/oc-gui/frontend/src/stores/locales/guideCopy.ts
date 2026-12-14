/** Page copy follows the order of the locales in the language chooser. */
const rows = {
  "guide.copy": ["Copy example", "复制示例", "複製範例", "例をコピー", "Copiar ejemplo"],
  "guide.copied": ["Copied", "已复制", "已複製", "コピーしました", "Copiado"],
  "guide.copyFailed": [
    "Could not copy. Select the text above to copy it manually.",
    "复制失败。请选中上方文本并手动复制。",
    "複製失敗。請選取上方文字並手動複製。",
    "コピーできませんでした。上のテキストを選んで手動でコピーしてください。",
    "No se pudo copiar. Selecciona el texto de arriba para copiarlo manualmente."
  ],
  "guide.compose": ["Compose", "编曲", "編曲", "作曲", "Componer"],
  "guide.terminal": ["Terminal", "终端", "終端機", "ターミナル", "Terminal"],
  "guide.jump": ["Jump to a page", "跳至页面", "跳至頁面", "ページを選択", "Ir a una página"],
  "guide.finish": ["Finish", "完成", "完成", "完了", "Finalizar"],
  "guide.dismiss": ["Dismiss", "关闭", "關閉", "閉じる", "Cerrar"],
  "guide.welcome.title": ["Welcome to OpenCompose", "欢迎使用 OpenCompose", "歡迎使用 OpenCompose", "OpenCompose へようこそ", "Te damos la bienvenida a OpenCompose"],
  "guide.welcome.body": [
    "OpenCompose is a digital audio workstation for writing, arranging and mixing music. Your song is an editable .ocp text file. The timeline shows when each part plays.",
    "OpenCompose 是一款用于作曲、编曲和混音的数字音频工作站。你的作品保存在可编辑的 .ocp 文本文件中。时间线显示各声部何时演奏。",
    "OpenCompose 是用於作曲、編曲和混音的數位音訊工作站。你的作品儲存在可編輯的 .ocp 文字檔中。時間軸顯示各聲部何時演奏。",
    "OpenCompose は作曲、編曲、ミックスのための DAW です。曲は編集可能な .ocp テキストファイルに保存され、各パートの演奏位置はタイムラインに表示されます。",
    "OpenCompose es una estación de trabajo de audio digital para componer, arreglar y mezclar música. Tu canción es un archivo de texto .ocp editable. La línea de tiempo muestra cuándo suena cada parte."
  ],
  "guide.welcome.clip": [
    "Write a phrase as a clip and place it twice. Change a note in the clip to hear it both times, or move just the second entrance.",
    "把一句旋律写成片段，放到两个位置。修改片段中的一个音，两次演奏都会变化。你也可以只移动第二次进入的位置。",
    "把一句旋律寫成片段，放到兩個位置。修改片段中的一個音，兩次演奏都會改變。你也可以只移動第二次進入的位置。",
    "フレーズをクリップに書き、2か所に配置します。音符を変えれば両方に反映され、2回目の入りだけを動かすこともできます。",
    "Escribe una frase en un clip y colócalo dos veces. Cambia una nota del clip para oírla en ambas entradas o mueve solo la segunda."
  ],
  "guide.welcome.assistant": [
    "Compose offline with built-in sounds. If you use the AI assistant, you can inspect its edits, listen to them and undo them.",
    "使用内置音色即可离线创作。如果启用 AI 助手，可以检查、试听并撤销它的修改。",
    "使用內建音色即可離線創作。如果啟用 AI 助手，可以檢查、試聽並復原它的修改。",
    "内蔵音源でオフラインでも作曲できます。AI アシスタントを使う場合は、編集内容を確認し、試聴してから元に戻せます。",
    "Compón sin conexión con los sonidos incluidos. Si usas el asistente de IA, puedes revisar sus cambios, escucharlos y deshacerlos."
  ],
  "guide.welcome.score": ["Score project shortcuts", "乐谱工程快捷键", "樂譜專案快捷鍵", "スコアプロジェクトのショートカット", "Atajos para proyectos de partitura"],
  "guide.preset.title": ["Choose an instrument preset", "选择乐器预设", "選擇樂器預設", "楽器プリセットを選ぶ", "Elige un preajuste de instrumento"],
  "guide.preset.start": [
    "After setup, choose {newProject} on the start screen or toolbar. Pick a new file. Open {editor} to edit the text.",
    "退出引导后，在起始页或工具栏中选择「{newProject}」。指定新文件后，打开 {editor} 编辑文本。",
    "離開指南後，在起始頁或工具列中選擇「{newProject}」。指定新檔案後，開啟 {editor} 編輯文字。",
    "設定後、開始画面かツールバーから「{newProject}」を選びます。新しいファイルを指定して {editor} を開き、テキストを編集します。",
    "Tras la configuración, elige {newProject} en la pantalla inicial o en la barra de herramientas. Selecciona un archivo nuevo y abre {editor} para editar el texto."
  ],
  "guide.preset.body": [
    "An instrument preset saves a source and its settings. Name it piano and choose the bundled SoundFont, program 0. For a synth, use the built-in OpenSynth instead.",
    "乐器预设保存音源和设置。将预设命名为 piano，选用随附的 SoundFont，音色编号为 0。合成音色可选内置的 OpenSynth。",
    "樂器預設會儲存音源和設定。將預設命名為 piano，選用隨附的 SoundFont，音色編號為 0。合成音色可選內建的 OpenSynth。",
    "楽器プリセットには音源と設定を保存します。piano という名前で、付属の SoundFont のプログラム 0 を選びます。シンセなら内蔵の OpenSynth も使えます。",
    "Un preajuste guarda una fuente de sonido y sus ajustes. Llámalo piano y elige el programa 0 del SoundFont incluido. Para un sonido de sintetizador, usa OpenSynth, también incluido."
  ],
  "guide.preset.next": [
    "The next page includes these lines. Use {apply} once the whole example is in place.",
    "下一页包含这几行。输入完整示例后再按「{apply}」。",
    "下一頁包含這幾行。輸入完整範例後再按「{apply}」。",
    "次のページにもこの行が含まれます。例全体を入力してから「{apply}」を押します。",
    "La página siguiente incluye estas líneas. Pulsa {apply} cuando tengas el ejemplo completo."
  ],
  "guide.clip.title": ["Put a clip on a track", "将片段放到轨道上", "將片段放到軌道上", "クリップをトラックに置く", "Coloca un clip en una pista"],
  "guide.clip.body": [
    "Copy this example. In a blank project created with {newProject}, replace the {editor} text and choose {apply}.",
    "复制示例。用「{newProject}」创建空白工程，替换 {editor} 文本，然后按「{apply}」。",
    "複製範例。用「{newProject}」建立空白專案，取代 {editor} 文字，然後按「{apply}」。",
    "例をコピーします。「{newProject}」で作った空のプロジェクトで {editor} のテキストを置き換え、「{apply}」を押します。",
    "Copia el ejemplo. En un proyecto vacío creado con {newProject}, sustituye el texto de {editor} y pulsa {apply}."
  ],
  "guide.clip.result": [
    "Inside the clip line, the keys instrument plays three notes with the piano preset. The Piano track places line at bars 1 and 2.",
    "在片段 line 中，乐器 keys 用 piano 预设演奏三个音。轨道 Piano 在第 1 和第 2 小节各放置一次 line。",
    "在片段 line 中，樂器 keys 用 piano 預設演奏三個音。軌道 Piano 在第 1 和第 2 小節各放置一次 line。",
    "クリップ line の楽器 keys が piano プリセットで3音を弾きます。トラック Piano の1小節目と2小節目に line が配置されます。",
    "En el clip line, el instrumento keys toca tres notas con el preajuste piano. La pista Piano coloca line en los compases 1 y 2."
  ],
  "guide.move.title": ["Leave a bar of silence", "中间空一小节", "中間空一小節", "1小節空ける", "Deja un compás de silencio"],
  "guide.move.shared": [
    "Change F4 to G4 in line and choose {apply}. Both plays change because they share the same clip.",
    "将 line 中的 F4 改为 G4，按「{apply}」。两处共用同一个片段，因此都会改变。",
    "將 line 中的 F4 改為 G4，按「{apply}」。兩處共用同一個片段，因此都會改變。",
    "line の F4 を G4 に変えて「{apply}」を押します。同じクリップを使うので両方の演奏が変わります。",
    "Cambia F4 por G4 en line y pulsa {apply}. Cambian ambas entradas porque comparten el mismo clip."
  ],
  "guide.move.body": [
    "Now move only the reply. Under {placement}, select Piano / reply. Enter 3:1 in {start} and choose {move}.",
    "现在只移动第二次演奏。在「{placement}」中选择 Piano / reply，在「{start}」输入 3:1 并按「{move}」。",
    "現在只移動第二次演奏。在「{placement}」中選擇 Piano / reply，在「{start}」輸入 3:1 並按「{move}」。",
    "次は2回目だけを動かします。「{placement}」で Piano / reply を選び、「{start}」に 3:1 を入力して「{move}」を押します。",
    "Mueve solo la respuesta. En {placement}, elige Piano / reply. Escribe 3:1 en {start} y pulsa {move}."
  ],
  "guide.move.result": [
    "The first entrance stays at bar 1. The reply starts on beat 1 of bar 3. Save the project to keep the change.",
    "第一次仍从第 1 小节开始，第二次从第 3 小节第 1 拍开始。保存工程即可保留修改。",
    "第一次仍從第 1 小節開始，第二次從第 3 小節第 1 拍開始。儲存專案即可保留修改。",
    "1回目は1小節目のまま、2回目は3小節目の1拍目から始まります。プロジェクトを保存しましょう。",
    "La primera entrada sigue en el compás 1. La respuesta empieza en el primer pulso del compás 3. Guarda el proyecto para conservar el cambio."
  ],
  "guide.mix.title": ["Share a reverb", "共用混响", "共用殘響", "リバーブを共有する", "Comparte una reverberación"],
  "guide.mix.start": [
    "Choose {newProject} to try this example in a separate file. Replace the {editor} text and choose {apply}.",
    "另选「{newProject}」试用此示例。替换 {editor} 文本，然后按「{apply}」。",
    "另選「{newProject}」試用此範例。取代 {editor} 文字，然後按「{apply}」。",
    "別の「{newProject}」で試します。{editor} のテキストを置き換え、「{apply}」を押します。",
    "Prueba este ejemplo aparte con {newProject}. Sustituye el texto de {editor} y pulsa {apply}."
  ],
  "guide.mix.body": [
    "Master gets the dry piano. The room bus gets 25% and returns only reverb. Send another instrument to room to share the effect. Omitting routes goes to master. An empty list [] disconnects the output.",
    "钢琴干声直达主输出。room 总线接收 25% 的信号，只返回混响。将其他乐器也发送到 room 即可共用混响。省略 routes 会送至主输出，空列表 [] 则断开输出。",
    "鋼琴乾聲直達主輸出。room 匯流排接收 25% 的訊號，只送回殘響。將其他樂器也傳送到 room 即可共用殘響。省略 routes 會送至主輸出，空清單 [] 則中斷輸出。",
    "原音はマスターへ、25% は room バスへ送ります。戻るのは残響のみです。別の楽器も room に送れば同じ残響がかかります。routes を省くとマスターへ、空の [] で出力を切ります。",
    "El piano seco llega a master. El bus room recibe un 25 % y devuelve solo reverberación. Envía otro instrumento a room para compartir el efecto. Si omites routes, la salida va a master. Una lista vacía [] la desconecta."
  ],
  "guide.sidechain.title": ["Make room for the kick", "为底鼓留出空间", "為大鼓留出空間", "キックに合わせてベースを下げる", "Haz sitio al bombo"],
  "guide.sidechain.body": [
    "The kick goes straight to master. A separate sidechain feed tells the duck compressor when to turn down the bass. The kick never mixes into the bass bus.",
    "底鼓直达主输出。独立的侧链信号告诉压缩器 duck 何时压低贝斯音量。底鼓不会混入贝斯总线。",
    "大鼓直達主輸出。獨立的側鏈訊號告訴壓縮器 duck 何時壓低貝斯音量。大鼓不會混入貝斯匯流排。",
    "キックの音は直接マスターへ送ります。別のサイドチェイン信号がコンプレッサー duck にベースを下げるタイミングを伝えます。ベースのバスにキックの音は混ざりません。",
    "El bombo va directo a master. Una señal aparte por la cadena lateral indica al compresor duck cuándo bajar el bajo. El bombo no se mezcla en el bus de bajo."
  ],
  "guide.scan.title": ["Find local sounds", "查找本地音色", "尋找本機音色", "手元の音源を探す", "Busca sonidos locales"],
  "guide.discovery": [
    "Scanning is optional. It may request access to Documents or external and network drives. Skip it to keep using the current list.",
    "扫描是可选的，可能需要访问“文稿”、外置磁盘或网络驱动器。跳过扫描即可继续使用当前列表。",
    "掃描是選用的，可能需要存取「文件」、外接磁碟或網路磁碟機。略過掃描即可繼續使用目前的清單。",
    "スキャンは任意です。書類フォルダや外付け・ネットワークドライブへのアクセスを求められる場合があります。スキップすると現在の一覧を使用できます。",
    "El análisis es opcional. Puede solicitar acceso a Documentos o a unidades externas y de red. Omítelo para seguir usando la lista actual."
  ],
  "guide.scanNow": ["Scan this computer", "扫描此电脑", "掃描這部電腦", "このコンピューターをスキャン", "Explorar este equipo"],
  "guide.scan.body": [
    "Built-in sounds work offline. Scan for plugins, instruments and samples if you want to use your own. If a sound is missing, connect its drive or add the folder to scan again.",
    "内置音色可离线使用。要用自己的插件、乐器和采样，可在此扫描。缺少音色时，请连接其所在的硬盘或添加文件夹并重新扫描。",
    "內建音色可離線使用。要用自己的外掛、樂器和取樣，可在此掃描。缺少音色時，請連接所在的磁碟或新增資料夾並重新掃描。",
    "内蔵音源はオフラインでも使えます。手元のプラグイン、楽器、サンプルを使う場合はスキャンします。見つからない場合はドライブを接続するか、フォルダーを追加して再スキャンしてください。",
    "Los sonidos integrados funcionan sin conexión. Explora el equipo para usar tus plugins, instrumentos y muestras. Si falta un sonido, conecta su unidad o añade la carpeta para repetir la búsqueda."
  ],
  "guide.scan.pending": [
    "The plugin inventory was still updating when these counts were taken. Update counts to include the latest results.",
    "统计时插件清单仍在更新。选择「更新统计」以查看最新结果。",
    "統計時外掛清單仍在更新。選擇「更新統計」以查看最新結果。",
    "集計時にプラグイン一覧を更新中でした。「再集計」で最新の結果を確認できます。",
    "La lista de plugins seguía actualizándose al contar los archivos. Actualiza los recuentos para ver los últimos resultados."
  ],
  "guide.scan.update": ["Update counts", "更新统计", "更新統計", "再集計", "Actualizar recuentos"],
  "guide.scan.partial": [
    "These counts may be incomplete.",
    "以下统计可能不完整。",
    "以下統計可能不完整。",
    "一部の項目は集計されていない可能性があります。",
    "Los recuentos pueden estar incompletos."
  ],
  "guide.scroll": [
    "Expand a list and scroll inside it to see more results.",
    "展开列表并在其中滚动，查看更多结果。",
    "展開清單並在其中捲動，查看更多結果。",
    "一覧を開き、中をスクロールすると続きが表示されます。",
    "Despliega cada lista y desplázate por ella para ver más resultados."
  ],
  "guide.picks.body": [
    "Load the signed catalog to see optional downloads. This checks local files and goes online if needed. Installing a sound or plugin starts a new scan.",
    "加载签名目录以查看可选下载。系统会检查本地文件，必要时联网。安装音色或插件后会重新扫描。",
    "載入簽署過的目錄以查看可選下載。系統會檢查本機檔案，必要時連線。安裝音色或外掛後會重新掃描。",
    "署名付きカタログを読み込むとダウンロード候補を表示します。ローカルファイルを確認し、必要に応じてネットに接続します。音源やプラグインのインストール後に再スキャンします。",
    "Carga el catálogo firmado para ver descargas opcionales. Se consultan archivos locales y, si es necesario, se usa internet. Instalar un sonido o plugin inicia otra búsqueda."
  ],
  "guide.packsFailed": [
    "Could not list starter sounds. {error}",
    "无法列出入门音色。{error}",
    "無法列出入門音色。{error}",
    "入門用サウンドの一覧を取得できませんでした。{error}",
    "No se pueden mostrar los sonidos para empezar. {error}"
  ],
  "guide.load": ["Load catalog", "加载目录", "載入目錄", "カタログを読み込む", "Cargar catálogo"],
  "guide.ai.body": [
    "AI is optional. To try it, add a provider and choose a model in Preferences. Only send music you want to share with that provider.",
    "AI 为可选功能。要试用，请在偏好设置中添加提供商并选择模型。只发送你愿意与该提供商分享的音乐。",
    "AI 是選用功能。要試用，請在偏好設定中新增供應商並選擇模型。只傳送你願意與該供應商分享的音樂。",
    "AI の利用は任意です。試す場合は環境設定でプロバイダーを追加し、モデルを選びます。プロバイダーと共有してよい曲だけを送信してください。",
    "La IA es opcional. Para probarla, añade un proveedor y elige un modelo en Preferencias. Envía solo música que quieras compartir con el proveedor."
  ],
  "guide.ask.title": ["Ask for one change", "请求一次小修改", "請求一次小修改", "ひとつだけ変更を頼む", "Pide un solo cambio"],
  "guide.ask.body": [
    "Open the two-phrase piano example. In the AI panel, choose {ask} for edit permission and send this request.",
    "打开演奏两次的钢琴示例。在 AI 面板中将编辑权限设为「{ask}」，然后发送以下请求。",
    "開啟演奏兩次的鋼琴範例。在 AI 面板中將編輯權限設為「{ask}」，然後傳送以下請求。",
    "ピアノを2回弾く例を開きます。AI パネルで編集権限を「{ask}」にして、次の依頼を送ります。",
    "Abre el ejemplo de piano con dos entradas. En el panel de IA, elige {ask} como permiso de edición y envía esta petición."
  ],
  "guide.ask.prompt": [
    "In the clip line, change only the last note from A4 to B4. Keep its length and both placements.",
    "在片段 line 中，只把最后一个音从 A4 改为 B4。保持时值和两处放置不变。",
    "在片段 line 中，只把最後一個音從 A4 改為 B4。保持時值和兩處放置不變。",
    "クリップ line の最後の音だけを A4 から B4 に変えてください。長さと2か所の配置はそのままにしてください。",
    "En el clip line, cambia solo la última nota de A4 a B4. Conserva su duración y ambas posiciones."
  ],
  "guide.ask.listen": [
    "Inspect the proposed change. Choose {approve} only if it matches. After the turn ends, play both phrases from the timeline. Use {undo} to restore the original ending.",
    "检查建议的修改。仅在符合要求时按「{approve}」。本轮结束后，从时间线播放两处旋律。按「{undo}」恢复原来的结尾。",
    "檢查建議的修改。僅在符合要求時按「{approve}」。本輪結束後，從時間軸播放兩處旋律。按「{undo}」還原原來的結尾。",
    "変更案を確認し、意図どおりなら「{approve}」を選びます。応答が終わったらタイムラインから両方を再生します。「{undo}」で元の終わり方に戻せます。",
    "Inspecciona la propuesta. Pulsa {approve} si coincide. Al terminar el turno, reproduce ambas frases desde la línea de tiempo. Usa {undo} para recuperar el final original."
  ],
  "guide.start.title": ["Run without a window", "无窗口运行", "無視窗執行", "ウィンドウを開かずに実行", "Trabaja sin ventana"],
  "guide.start.body": [
    "A terminal client can use project tools without a model. With matching ocp and oc-gui builds and a separate profile, set $work to a folder containing your saved clip project song.ocp.",
    "终端客户端无需模型即可使用工程工具。使用配套的 ocp 和 oc-gui 版本及单独的配置目录，将 $work 设为包含已保存片段工程 song.ocp 的文件夹。",
    "終端機用戶端無需模型即可使用專案工具。使用相符的 ocp 和 oc-gui 版本與獨立的設定檔，將 $work 設為包含已儲存片段專案 song.ocp 的資料夾。",
    "ターミナルからモデルなしでプロジェクトのツールを使えます。同じビルドの ocp と oc-gui、別のプロファイルを使い、保存済みのクリッププロジェクト song.ocp があるフォルダーを $work に設定します。",
    "Puedes usar las herramientas sin modelo desde la terminal. Usa versiones compatibles de ocp y oc-gui y un perfil independiente. Asigna a $work la carpeta que contiene tu proyecto de clips guardado como song.ocp."
  ],
  "guide.start.policy": [
    "This starts read-only. Add --allow-edits at launch only to save permitted edits directly. Set $host, $conversation, $work and $project from host, session, workspace and project in the reply. Check status, then shut down when finished.",
    "默认只读。仅在允许直接保存修改时，才在启动时加上 --allow-edits。将响应中的 host、session、workspace、project 依次赋给 $host、$conversation、$work、$project。检查状态，用完后关闭。",
    "預設為唯讀。僅在允許直接儲存修改時，才在啟動時加上 --allow-edits。將回應中的 host、session、workspace、project 依序指派給 $host、$conversation、$work、$project。檢查狀態，用完後關閉。",
    "既定は読み取り専用です。許可された編集を直接保存するには起動時に --allow-edits を付けます。応答の host、session、workspace、project を順に $host、$conversation、$work、$project に設定します。状態を確認し、作業後に終了します。",
    "Inicias en modo de solo lectura. Añade --allow-edits al inicio para guardar directamente los cambios permitidos. Asigna host, session, workspace y project de la respuesta a $host, $conversation, $work y $project. Consulta el estado y cierra al terminar."
  ],
  "guide.attach.title": ["Connect to an open session", "连接已打开的会话", "連線至開啟的工作階段", "開いているセッションに接続", "Conecta con una sesión abierta"],
  "guide.attach.body": [
    "Launch the desktop with OPENCOMPOSE_SESSION_ATTACH=1. Open a saved project in its workspace. In the AI panel, select its conversation or use + ({create}) to start one without a provider. Discover it from a terminal using the same profile.",
    "设置环境变量 OPENCOMPOSE_SESSION_ATTACH=1 后启动桌面应用。在工作区内打开已保存的工程。在 AI 面板选择工程的对话，或按 +（{create}）创建对话，无需配置服务商。在使用同一配置目录的终端查找会话。",
    "設定環境變數 OPENCOMPOSE_SESSION_ATTACH=1 後啟動桌面應用程式。在工作區內開啟已儲存的專案。在 AI 面板選擇專案的對話，或按 +（{create}）建立對話，無需設定供應商。在使用相同設定檔的終端機尋找工作階段。",
    "環境変数 OPENCOMPOSE_SESSION_ATTACH=1 でアプリを起動し、ワークスペース内の保存済みプロジェクトを開きます。AI パネルでその会話を選ぶか、+（{create}）でプロバイダーなしで会話を始めます。同じプロファイルのターミナルでセッションを探します。",
    "Inicia la aplicación con OPENCOMPOSE_SESSION_ATTACH=1. Abre un proyecto guardado en su espacio de trabajo. En el panel de IA, elige su conversación o pulsa + ({create}) para iniciar una sin proveedor. Busca la sesión desde una terminal con el mismo perfil."
  ],
  "guide.attach.verify": [
    "Check mode is desktop. Verify host, session, workspace and project. Set $host, $conversation, $work and $project to those exact values. Attach, then detach when finished.",
    "确认 mode 为 desktop，核对 host、session、workspace、project。将这些值依次原样赋给 $host、$conversation、$work、$project。连接后，完成操作时断开。",
    "確認 mode 為 desktop，核對 host、session、workspace、project。將這些值依序原樣指派給 $host、$conversation、$work、$project。連線後，完成操作時中斷連線。",
    "mode が desktop であることを確認します。host、session、workspace、project を照合し、順に $host、$conversation、$work、$project に設定します。接続後、作業が終わったら切断します。",
    "Comprueba que mode sea desktop. Verifica host, session, workspace y project. Asigna esos valores exactos a $host, $conversation, $work y $project. Conecta y desconecta al terminar."
  ],
  "guide.attach.policy": [
    "The desktop controls saving. Both modes respect saved tools and permissions. Calls needing approval are refused. Reopening a project or conversation requires fresh discovery.",
    "由桌面应用决定何时保存。两种模式都遵守已保存的工具选择和权限，需要批准的调用会被拒绝。重新打开工程或对话后需再次查找会话。",
    "由桌面應用程式決定何時儲存。兩種模式都遵守已儲存的工具選擇和權限，需要核准的呼叫會遭拒。重新開啟專案或對話後須再次尋找工作階段。",
    "保存はアプリ側で行います。どちらのモードも保存済みのツールと権限に従い、承認が必要な呼び出しは拒否します。プロジェクトや会話を開き直したら再度検索します。",
    "El guardado se controla desde la aplicación. Ambos modos respetan las herramientas y los permisos guardados. Las llamadas que requieren aprobación se rechazan. Si vuelves a abrir el proyecto o la conversación, repite la búsqueda."
  ],
} as const satisfies Record<string, readonly [string, string, string, string, string]>;

const column = (index: number) => Object.fromEntries(
  Object.entries(rows).map(([key, values]) => [key, values[index]]),
) as Record<keyof typeof rows, string>;

export const guideCopy = {
  en: column(0), "zh-Hans": column(1), "zh-Hant": column(2), ja: column(3), es: column(4),
};
