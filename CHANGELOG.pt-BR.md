# Novidades

[English](CHANGELOG.md)

## 1.0.0-rc.3 - 2026-12-22

O Open Explorer 1.0.0-rc.3 traz pastas expansíveis no modo Detalhes e Colunas laterais sob demanda, uma barra lateral de navegação redesenhada com reordenação por arrastar e painel flutuante Personalizar barra lateral, fundo translúcido do Windows 11 sem precisar reiniciar, além de rolagem e animações mais fluidas.

### Pastas expansíveis e Colunas laterais

- Expanda e recolha pastas direto dentro da lista no modo Detalhes usando as setas das pastas, as linhas verticais de recuo clicáveis ou as teclas `Direita` e `Esquerda`, com suporte a seleção entre várias pastas, arrastar e soltar, pastas em nuvens ou servidores e desbloqueio de pastas criptografadas (controlado por Pastas expansíveis no painel Layout).
- Abra qualquer pasta em uma coluna ao lado a partir de Detalhes, Lista, Cartões ou Grade pelo botão `>` na borda direita da pasta, por Abrir em coluna ao lado no menu de contexto ou por `Alt+Direita` (controlado por Colunas laterais no painel Layout). Arraste as divisórias para redimensionar uma coluna (`Alt`+arrastar para redimensionar todas, clique duplo para ajustar automaticamente) e aperte `Esc` ou `Esquerda` para voltar à lista principal.

### Barra lateral de navegação

- A barra lateral esquerda agora organiza pastas fixadas e de acesso rápido em Locais, discos locais em Armazenamento e contas na nuvem e servidores em uma seção recolhível Nuvens e Servidores acima de Este Computador e Rede, com Arquivos recentes recolhido por padrão e animações suaves ao abrir e fechar grupos.
- Reordene itens de Locais e seções da barra lateral arrastando-os diretamente na própria barra (`Esc` cancela), ou abra o novo painel flutuante e arrastável Personalizar barra lateral para mostrar, ocultar e reordenar seções, ligar ou desligar separadamente Barras de espaço nos discos locais, Barras de espaço nas contas na nuvem e Agrupar contas na nuvem, ou clicar em Restaurar padrão sem bloquear o uso da barra lateral.

### Aparência, velocidade e transferências

- Ativar Fundo translúcido do Windows 11 (Mica, Mica Alt ou Acrílico) em Opções › Experimental agora passa a valer na hora, sem precisar reiniciar o Open Explorer, acompanhando o tema Claro ou Escuro ativo e preservando o progresso na barra de tarefas.
- O zoom da lista, a seleção pelo teclado, a reordenação ao ordenar, o esmaecimento da seleção por laço e a auto-rolagem nas bordas agora rodam na taxa de atualização nativa do monitor (como 144 Hz ou 240 Hz), e a atualização dos motores gráficos e de rolagem traz rolagem acelerada pela placa de vídeo mais suave em prévias, barras laterais e listas, menor uso de processador e memória gráfica em espera ou minimizado, além de barras de janela vetoriais nítidas e botões laterais Voltar/Avançar do mouse no Linux (Wayland).
- Transferências na fila agora rodam por ordem de chegada em cada tipo de operação, mantendo os itens em movimento esmaecidos no lugar até o lote terminar para que a lista fique firme sob o cursor enquanto arquivos são movidos.
- Quando um sistema Windows ou Linux não tiver codec AVIF instalado, o Open Explorer lembra disso durante a sessão e faz a queda limpa (usando miniaturas do Windows para arquivos locais) em vez de mostrar erros de leitura ou baixar arquivos AVIF da nuvem repetidamente.

### Correções

- Arrastar itens da nuvem entre painéis dentro do Open Explorer no Windows podia travar a interface. O arraste entre painéis agora funciona sem travamentos.
- Mover itens a partir de resultados de busca do Google Drive (ou subpastas da lixeira) fazia a lista recarregar e piscar. Os resultados de busca agora permanecem estáveis após mover arquivos.
- No modo Detalhes, o destaque deslizante ao passar o mouse podia ficar preso ou deslizar de uma linha antiga ao trocar de pasta ou aba, iniciar uma seleção por laço ou quando a lista diminuía. Agora ele limpa corretamente e acompanha a linha sob o cursor ao entrar novamente.
- Dicas flutuantes podiam permanecer visíveis após clicar em um controle, e no macOS o `Ctrl+Tab` / `Ctrl+Shift+Tab`, o redimensionamento ao vivo da janela e a extensão ao usar Salvar como podiam falhar. Agora as dicas somem no clique e essas interações no macOS funcionam corretamente.

## 1.0.0-rc.2 - 2026-12-16

O Open Explorer 1.0.0-rc.2 traz suporte nativo ao Seafile, um menu de contexto personalizável com pastas Fixadas, arquivos Recentes e ações de arquivos compactados, rotação e zoom em prévias e comparações de imagem, além de um motor mais rápido e mais leve.

### Seafile

- Conecte-se diretamente a servidores Seafile próprios ou na nuvem com endereço do servidor, e-mail ou usuário, verificação em duas etapas e bibliotecas criptografadas (a senha da biblioteca fica apenas na memória e nunca é salva no disco).
- Contas do Seafile mostram a cota de armazenamento em Contas, suportam downloads retomáveis, envios em partes e cópia, movimentação e exclusão no próprio servidor, além de funcionarem pela linha de comando (`seafile-<name>`).

### Menu de contexto, Acesso Rápido e arquivos compactados

- Um menu do botão direito modular traz os estilos Compacto (barra de ícones no topo) e Clássico, submenus agrupados de Novo, Extrair, Mais ações e Ordenar por, e uma nova aba Opções › Menu de contexto (também acessível por Personalizar menu…) com pré-visualização ao vivo e chaves individuais.
- Clique com o botão direito ou use a barra de comandos do painel para criar pastas, arquivos em branco e modelos Novo do sistema (Windows e Linux), Duplicar itens, Copiar caminho, Abrir com…, Abrir no Terminal, Mostrar no gerenciador do sistema, Inverter seleção e usar botões rápidos de Recortar, Copiar, Colar, Renomear, Excluir e Ordenar.
- Fixe pastas favoritas em Fixados na barra lateral com Fixar no Acesso Rápido e volte rapidamente a arquivos abertos recentemente em Recentes.
- Extraia arquivos compactados locais com Extrair aqui ou Extrair para pasta, ou compacte itens com Compactar para ZIP, escolhendo entre extrator automático, nativo ou personalizado em Opções (também disponível na linha de comando como `extract`, `compress`, `touch` e `open-with`).

### Prévia rápida e comparação de arquivos

- A prévia de imagens no Espaço agora desenha textos dentro de arquivos SVG usando as fontes do aplicativo, ganha os botões Girar 90° à esquerda / Girar 90° à direita (`R` / `Shift+R`) e Preencher / Caber ao lado da barra de zoom, e oferece a caixa Abrir após salvar ao salvar em WebP.
- A Comparação de imagens agora permite zoom sincronizado (`Ctrl+Roda` ou pinça) e arrasto nas duas imagens juntas, com botão Ajustar (`Esc`) para redefinir o zoom.

### Renomear em massa, navegação e diálogos

- O editor de Script Pascal em Renomear em massa ganha cores de sintaxe, numeração de linhas e sublinhado vermelho no trecho exato de erros de sintaxe.
- Escolha várias pastas de uma vez com Adicionar pastas… em Renomear em massa (com caixas Incluir subpastas e Somente leitura, que trava a renomeação quando marcada) e Abrir pastas… na tela de nova aba.
- Abrir uma nova aba (`+`, `Ctrl+T` ou Nova aba) agora duplica a pasta atual em todos os modos em vez de abrir a tela de escolha de local.
- Navegue pelos botões do painel, barra de endereço, árvore de pastas e lista de arquivos com `Tab` / `Shift+Tab` (e alterne entre painéis com `F6`), além de abrir pastas locais, revelar arquivos ou iniciar buscas locais por links `openexplorer://`.

### Velocidade, memória e instaladores

- Motores atualizados de gráficos, layout, Markdown e leitura de imagens deixam o aplicativo menor e mais rápido, com rolagem mais ágil na Grade, miniaturas do primeiro quadro em GIF e WebP animados, restauração da posição da rolagem com múltiplos pontos de referência ao trocar de aba ou atualizar, e fila separada com botão Tentar novamente para prévias na nuvem e capas de mídia.
- Após 30 segundos minimizado ou escondido na bandeja do sistema, a memória da placa de vídeo e as miniaturas em cache são liberadas automaticamente, mantendo suas abas e pastas abertas intactas.
- Os lançamentos de Linux agora incluem pacotes `.deb` e `.AppImage` junto com o arquivo compactado, e o Windows ganha uma opção de instalador nativo por usuário ao lado do instalador atual e da versão portátil.

### Correções

- Fotos grandes (a partir de 7 MP) abertas na prévia do Espaço podiam piscar e redesenhar sem parar. Agora abrem de forma estável, sem piscar.
- Dar clique duplo na barra de título da janela Registrar conta maximizava a janela sem querer. Agora ela mantém o tamanho correto.
- A dica do botão Subir mostrava um atalho desatualizado em vez de `Alt+Cima`. Agora exibe `Alt+Cima`.

## 1.0.0-rc.1 - 2026-12-14

O Open Explorer 1.0.0-rc.1 traz reprodução de vídeo e áudio na prévia rápida, um novo painel de Layout com Cartões e miniaturas reais, comparação de arquivos, plugins em JavaScript isolados, abas arrastáveis, Modo explorador de arquivos e cópias paralelas em SSDs.

### Prévia rápida

- Apertar Espaço sobre um vídeo ou áudio reproduz o arquivo com som no Windows, Linux e macOS, com controles de reproduzir/pausar, barra de progresso, volume e silenciar. Vídeos HDR de 10 bits aparecem com as cores reais em vez de tela preta.
- Vídeos e áudios acima de 64 MB são reproduzidos por streaming sob demanda direto do Google Drive, OneDrive, Dropbox, Backblaze B2, MEGA, SFTP e WebDAV.
- As imagens agora mostram fotos HEIC, HEIF e OpenEXR, fotos JPEG XL em alta resolução e imagens maiores que 8192 px (reduzidas para caber em vez de recusadas) em todos os sistemas.
- Os botões Copiar como WebP e Salvar como WebP exportam imagens e páginas de PDF da prévia em WebP com um clique.
- A prévia de Markdown desenha diagramas Mermaid, torna links dentro de código em linha clicáveis e lida com tabelas largas ou muito grandes.
- PDFs com páginas de tamanhos variados rolam com precisão e mantêm o ponto da leitura quando você redimensiona a janela.
- No macOS, documentos `.docx`, `.xlsx` e `.pages` abrem na prévia com Espaço, tanto locais quanto em nuvens ou servidores.

### Layout, miniaturas e Este computador

- O botão Layout de cada painel abre um painel com os modos Detalhes, Lista, Cartões e Grade, um controle deslizante de Tamanho em cinco níveis e chaves para Itens ocultos, Extensões de arquivo e Layout adaptável.
- O modo Cartões mostra o ícone de cada item ao lado do nome, tipo e tamanho ou data, e ícones maiores que 48 pt usam miniaturas nítidas de 256 px.
- O modo Grade exibe miniaturas reais e sem cortes para fotos locais, SVGs e vídeos (com selo de vídeo no canto).
- Desligar Extensões de arquivo oculta as extensões nas listas de arquivos mantendo o nome completo em todo o resto, inclusive ao renomear.
- Ligar Layout adaptável lembra o layout e o tamanho escolhidos em cada pasta (para as últimas 2.000 pastas) e abre pastas de fotos ou vídeos em Grade por padrão.
- A árvore de pastas ganha o grupo Unidades com barras de espaço livre dos discos e barras de cota em Contas para Google Drive, OneDrive, Dropbox e MEGA. Este computador mostra cartões de Dispositivos e unidades e Nuvens (escolha quais nuvens aparecem em Mostrar em Unidades), e o comando `about` da linha de comando também aceita caminhos locais.

### Abas, Modo explorador de arquivos e atalhos

- Arraste abas para reordenar ou mover para outro painel (segure Ctrl para copiar). Clique com o botão direito numa aba para duplicar, renomear (`F2`), mover para o outro painel, abrir em nova janela, fechar as outras abas ou as da esquerda/direita, ou reabrir abas fechadas (`Ctrl+Shift+T`, até 20 guardadas).
- A nova chave Modo explorador de arquivos em Opções › Experimental coloca as abas dos painéis de cima direto na barra de título e leva Contas, Sincronizar, Agendar e Opções para o menu `⋯`. Nesse modo, `Ctrl+T` abre uma nova aba na pasta atual.
- Atalhos conhecidos do Explorador de Arquivos agora funcionam em toda a janela: `Ctrl+Tab`/`Ctrl+Shift+Tab` e `Ctrl+1`–`Ctrl+9` alternam abas, clique do meio fecha uma aba ou abre uma pasta em segundo plano, `Backspace` volta, `Alt+Cima` sobe, `Ctrl+E`/`F3` abrem a busca, `Ctrl+D` envia para a lixeira, `Shift+Del` apaga de vez em discos locais e no Google Drive, `Ctrl+Shift+1/2/3/5/6` trocam o modo de visualização e `Ctrl+N` abre uma nova janela na pasta atual.

### Comparação de arquivos

- Clique com o botão direito em Comparar sobre duas imagens ou dois arquivos de texto (no mesmo painel ou entre painéis), ou clique em Comparar na janela de conflito de arquivos antes de substituir.
- Imagens podem ser comparadas Lado a lado ou com Deslizar; arquivos de texto mostram diferenças nos modos Unificado e Lado a lado com contagem de linhas adicionadas e removidas.

### Plugins

- Plugins em JavaScript rodando em sandbox podem adicionar visualizações personalizadas e ações no menu do botão direito em pastas locais, com Permissões e Configurações por plugin (campos secretos ficam protegidos no cofre de credenciais do sistema).
- Em Opções › Plugins você ativa, recarrega ou remove plugins Instalados e explora o Catálogo da comunidade, que já traz os plugins de exemplo Games (grade de capas com busca automática) e Flatten. Visualizações de plugin ficam lembradas por pasta mesmo após reiniciar.

### Velocidade e transferências

- Cópias locais, movimentações entre discos e mesclagens em pastas existentes agora copiam vários arquivos ao mesmo tempo em SSDs no Windows, Linux e macOS, usando caminhos rápidos nativos nos sistemas de arquivos suportados. A linha de comando usa o mesmo motor e respeita `--transfers`.
- Notificações do sistema (configuráveis em Opções › Transferências) avisam quando uma transferência longa, sincronização ou tarefa agendada termina ou falha, e a barra de tarefas do Windows e o Dock do macOS mostram o número de transferências ativas.
- A rolagem pela roda do mouse começa mais rápido por padrão; em Opções › Animações › Rolagem › Rolagem pela roda do mouse você pode escolher Suave e rápida, Suave (anterior) ou Desligada.
- Menor uso de memória RAM e GPU em prévias, pastas grandes e janelas secundárias fechadas, além de prévias de PDF e texto mais rápidas.

### Outras melhorias

- Pastas locais abertas num painel agora atualizam sozinhas quando outro programa adiciona, renomeia ou apaga arquivos, sem travar a pasta nem impedir a ejeção de unidades USB.
- Os painéis de Explorar e a fila de transferências encostam nas bordas da janela sem margem em volta, e a janela de Opções acompanha o tamanho da janela principal.

### Correções

- Enviar arquivos para uma pasta de nuvem ou servidor para a qual eles já estavam sendo enviados podia gerar envios duplicados. Itens que já estão a caminho daquela pasta agora ficam de fora com aviso na barra de status.
- No macOS, enviar itens para a Lixeira passava pela automação do Finder, o que podia pedir permissão, deixar arquivos `.DS_Store` para trás e tocar o som da lixeira repetidas vezes. Agora usa diretamente a API nativa de Lixeira do sistema.
- Clicar numa aba, no botão de fechar dela, em `+` ou na área vazia da barra de abas deixava os atalhos do painel (`Ctrl+T`, `Ctrl+W`, `F5` e outros) sem resposta até clicar na lista de arquivos. Os atalhos de aba e painel agora funcionam onde quer que o foco do teclado esteja.
- Apertar `Ctrl+Z` depois de escolher um item anterior com as setas para cima ou para baixo no campo de endereço ou na busca não fazia nada. Agora desfaz de volta para o que você tinha digitado.
- No modo Lista, com o Windows configurado para rolar uma tela por vez, a roda do mouse movia as colunas pela altura da lista em vez da largura. Agora avança pela largura da tela.
- Na janela Selecionar pasta, Nova pasta (e Renomear, Propriedades e Excluir) podia levar segundos para aparecer. Os diálogos ali agora abrem na hora.
- Apertar `Enter` nos campos de várias linhas dos filtros de Sincronizar e do editor de regras fechava a janela em vez de pular de linha. Agora `Enter` insere uma quebra de linha e `Ctrl+Enter` (`Cmd+Enter` no macOS) confirma.
- Em discos do Windows, renomear ou criar uma pasta com emoji podia passar pelo limite de 255 caracteres e falhar no disco porque o Windows conta unidades UTF-16. O campo agora conta unidades UTF-16 para o nome sempre caber.
- No Windows, uma janela maximizada restaurada da barra de tarefas ou da bandeja podia voltar sem estar maximizada, o ícone da bandeja não voltava depois de reiniciar o Explorador do Windows e janelas com Mica ou Acrylic continuavam redesenhando paradas. Os três casos foram corrigidos, e o ícone da bandeja agora usa desenhos nítidos em vários tamanhos.
- No editor de regras, rolar um campo de várias linhas podia fechar o aplicativo com erro. Agora rola normalmente.
- Alternar entre 1, 2 e 4 painéis deslizava devagar em vez de mudar na hora, e no modo Detalhes com um painel a linha do cabeçalho das colunas parava antes da borda direita. Ambos foram corrigidos.
- No macOS, trocar para a sessão de outro usuário deixava o Backblaze B2 e o Telegram checando em segundo plano. Agora pausam até a sua sessão voltar.

## 0.9.0 - 2026-12-04

O Open Explorer 0.9.0 mostra a prévia dos arquivos no Espaço, guarda pastas criptografadas em servidores e nuvens, roda tarefas agendadas mesmo com o aplicativo fechado e traz uma linha de comando no estilo do rclone.

### Prévia rápida

- O Espaço sobre um arquivo mostra ele por cima da janela, do seu computador, das nuvens e dos servidores. Os botões dela vão para o arquivo anterior e o próximo.
- As imagens abrem nos formatos de sempre e também em TIFF, AVIF e JPEG XL. No Windows, HEIC, RAW de câmera e imagens muito grandes aparecem pela miniatura do próprio Windows.
- Arquivos de texto, código e Markdown aparecem numa folha, e PDFs página por página. Texto em chinês, japonês e coreano num PDF que não traz as próprias fontes é desenhado com as fontes do sistema.

### Pastas criptografadas

- Nova pasta criptografada cria uma pasta cujos arquivos são criptografados neste computador antes de irem para um servidor ou nuvem. Com a senha, o painel mostra os arquivos como em qualquer pasta.
- Abrir como pasta criptografada abre uma criada pelo rclone, que usa o mesmo formato.
- A senha pode ficar guardada no cofre de credenciais deste computador, nunca num arquivo. Reconectar uma conta também reconecta as pastas criptografadas dela.

### Tarefas agendadas

- Tarefas agendadas copiam, movem ou sincronizam pastas uma vez num horário marcado, a cada tantos dias, semanas ou meses, ou cada vez que você entra no computador.
- As tarefas rodam mesmo com o Open Explorer fechado, no Windows (a cópia portátil também), no Linux e no macOS. Uma tarefa que não pôde rodar na hora dela aparece como Pulada.

### Linha de comando

- Uma linha de comando no estilo do rclone chega a todos os lugares que os painéis alcançam: listar, criar pastas, copiar, mover, sincronizar, comparar, excluir, mostrar o espaço usado e medir a velocidade, com `--dry-run` e `--json` onde fazem sentido.
- No Windows, o `openexplorer-cli` fica no PATH depois da instalação, e o `copy -P` mostra o andamento enquanto copia.

### Outras melhorias

- Renomear no Google Drive, OneDrive, Dropbox, MEGA e servidores aparece no painel conforme cada item é confirmado.
- O campo de endereço tem o menu do botão direito do próprio aplicativo: Recortar, Copiar, Colar, Colar e ir e Selecionar tudo, com ícones e atalhos.
- Um menu do botão direito abre na hora onde você clica, mesmo enquanto outro está fechando.
- A rolagem da roda do mouse começa na hora, sem arrancada lenta, em todas as janelas.
- Um clique na trilha da barra de rolagem de uma lista anda exatamente as linhas que estão à vista.
- Leitores de tela contam uma pasta da árvore entre as irmãs dela.
- Opções › Geral › Sobre lista as licenças de terceiros.

### Correções

- No modo Lista, em que os itens ficam em colunas da esquerda para a direita, a roda do mouse não fazia nada. Agora ela rola as colunas para o lado, como no Explorador do Windows.
- A sincronização podia perder um arquivo cujo nome muda só em maiúsculas e minúsculas entre os dois lados, como Docs\a.txt e docs\a.txt: ela achava que eram dois arquivos, copiava um e apagava o outro. Agora entende que são o mesmo arquivo.
- Uma cópia no computador interrompida no meio (a janela fechada, o aplicativo encerrado) podia deixar um arquivo incompleto com o nome verdadeiro. Arquivos grandes agora só recebem o nome quando estão inteiros.
- No Linux e no macOS, Cancelar esperava o arquivo que estava sendo copiado terminar, mesmo um arquivo de vários gigabytes. Agora para no meio do arquivo e apaga a parte copiada.
- No Linux e no macOS, um arquivo copiado ficava com a data de hoje, e uma sincronização logo depois copiava tudo de novo. Agora as cópias mantêm a data do original.
- No Linux, as contas de nuvem precisavam entrar de novo depois de cada reinício. Agora os logins ficam guardados no chaveiro do sistema (GNOME Keyring, KWallet).
- No Linux e no macOS, Transferências e as mensagens de cópia escreviam os caminhos com barra invertida, como "Servidor\arquivo.txt". Agora usam "/".
- Num caminho profundo numa janela estreita, a barra de endereço encolhia cada passo até sobrarem só as setas. Agora a pasta aberta mantém o nome.
- Com o tema claro num Windows configurado para apps escuros, alguns menus e dicas desenhados pelo Windows saíam escuros. Agora seguem o tema escolhido em Opções.

## 0.8.0 - 2026-12-01

O Open Explorer 0.8.0 dá um visual novo e único ao aplicativo inteiro, solta arquivos nas pastas da árvore e da lista, e continua de onde parou depois que o computador dorme.

### Antes de atualizar

- No Windows, se você está na 0.6.0 ou anterior e o seu nome de usuário tem letras como ã, é ou ç, a atualização automática falha. Baixe o instalador da 0.8.0 na página desta versão e execute-o uma vez; suas configurações e contas continuam.

### Visual novo

- Opções, Sincronizar e Adicionar conta são organizadas em cartões, com o mesmo visual em todo o aplicativo.
- Contas lista cada conta na largura toda, com uma linha de espaço usado mais curta e os botões aparecendo quando o ponteiro está sobre ela.
- As janelas de diálogo ficaram menores e do tamanho do que perguntam, como Nova pasta, Propriedades, Excluir, Compartilhar e a pergunta antes de sair.
- Os menus do botão direito e os outros menus do aplicativo têm o mesmo visual: brancos, mais arredondados, com uma borda leve.
- Transferências mostra o estado de cada item numa etiqueta colorida, com uma barra de resumo no topo e um botão de cancelar em cada linha.
- Sincronizar mostra o nome da sincronização e os botões num cabeçalho e as contagens em etiquetas, e o Filtro usa chaves de liga e desliga.
- Renomear em massa escolhe o modo num controle segmentado, e as Regras vêm em grupos com uma busca.

### Arrastar e soltar

- Solte arquivos sobre uma pasta da árvore ou da lista para colocá-los nela. A pasta fica destacada enquanto o arraste está sobre ela.
- Onde os itens não podem ir, o ponteiro vira o sinal vermelho de "não é possível soltar", e o aplicativo diz o motivo.
- No Windows, os itens do Google Drive, de nuvem e de servidor que você arrasta mostram os ponteiros de mover, copiar e não é possível soltar na janela inteira.
- A roda do mouse e as bordas da lista rolam a lista enquanto você arrasta.

### Google Drive

- Cada item que uma movimentação, cópia ou renomeação trata sai de um painel e aparece no outro assim que o Google confirma, também nos painéis abertos na mesma pasta.
- Arrastar ou recortar itens dos resultados da pesquisa agora move em vez de copiar.

### Pesquisa

- O campo de pesquisa tem um × que o esvazia e sai dos resultados, no seu computador, nos servidores e no Google Drive.
- No Google Drive, Enter com o campo de pesquisa vazio sai dos resultados e volta para onde a pesquisa começou.
- Numa pasta aberta a partir dos resultados da pesquisa do Google Drive, o campo vazio e Enter, Esc ou o × voltam primeiro para os resultados.

### Suspensão e retorno

- Depois que o computador volta da suspensão, o aplicativo espera a rede, conecta de novo aos servidores e ao Telegram, e as pastas de nuvem na tela se atualizam alguns segundos depois.
- Uma transferência interrompida pela suspensão roda de novo quando uma segunda tentativa é segura.
- Com a tela bloqueada, o Backblaze B2 e o Telegram param de procurar mudanças, como já fazem quando outra janela está na frente.

### Outras melhorias

- A partir desta versão, a janela de atualização mostra as novidades no idioma do aplicativo.
- A partir desta versão, as atualizações no Windows se instalam sem mostrar a janela do instalador. O Windows ainda pode pedir permissão de administrador.
- Arrastar o marcador da barra de rolagem move a lista no sentido do ponteiro, e a rolagem ficou mais leve.
- O cursor de texto pisca no ritmo do seu sistema.
- Enter aciona o botão em foco em todas as janelas.
- As setas do teclado passam de um cartão para outro em Adicionar conta.
- Os campos de nome param em 255 caracteres, o maior nome que o Windows aceita.
- Um tamanho sempre fica numa linha só.
- Quando o sistema desliga ou encerra a sua sessão, o aplicativo não começa nada novo enquanto fecha.

## 0.7.2 - 2026-11-30

O Open Explorer 0.7.2 move ou copia o que você arrasta entre os painéis conforme o destino, e copia entre duas contas do Google Drive.

### Antes de atualizar

- No Windows, se você está na 0.6.0 ou anterior e o seu nome de usuário tem letras como ã, é ou ç, a atualização automática falha. Baixe o instalador da 0.7.2 na página desta versão e execute-o uma vez; suas configurações e contas continuam.

### Arrastar e soltar

- Arrastar entre painéis move dentro de um mesmo lugar e copia entre lugares diferentes. Um lugar é um disco do seu computador, uma conta de nuvem ou um servidor.
- Os arquivos do seu computador funcionam como antes: no mesmo disco, move; para outro disco ou uma nuvem, copia.
- No Windows, os itens arrastados de um painel do Google Drive, de nuvem ou de servidor agora são movidos dentro da mesma conta. Antes, eram sempre copiados.
- Entre duas contas do Google Drive, arrastar move quando uma delas pode mover itens nas duas pastas, como um drive compartilhado em que as duas contas estão. Senão, copia, e o original fica onde estava.
- Segure Ctrl para copiar em vez de mover.
- Os itens arrastados de um painel do Google Drive, de nuvem ou de servidor caem no painel sob o ponteiro, com um, dois ou quatro painéis, e também sobre as abas dele.

### Google Drive entre contas

- Copiar e Colar, Recortar e Colar e as setas entre os painéis agora funcionam entre duas contas do Google Drive.
- Quando uma das contas alcança as duas pastas, o próprio Google copia ou move os itens, sem baixá-los.
- Senão, o aplicativo baixa os itens de uma conta e os envia para a outra.
- Documentos, Planilhas e Apresentações Google copiados assim chegam como arquivos do Word, Excel e PowerPoint, e Recortar deixa os originais onde estão.
- Itens de várias contas colados numa mesma pasta vão uma conta depois da outra, então um nome já usado é perguntado em vez de aparecer duas vezes.

### Correções

- Copiar resultados da pesquisa de várias contas do Google Drive para um servidor não deixa mais um arquivo sobrescrever outro de mesmo nome.
