# SuperVodka v0.9.4

**Fork otimizado do [VODKA v0.9.2](https://vodka.build/) (`larp`) para Windows x64 — compatível com NVIDIA RTX e AMD Radeon (RDNA 2/3/4).**

O **SuperVodka** mantém **paridade gráfica 1:1 com o console** enquanto adiciona otimizações de motor, CPU, memória, áudio, vídeo e shaders, além de um **instalador guiado de 1 clique** que detecta sua placa de vídeo automaticamente.

> [!IMPORTANT]
> **Este repositório e o ZIP de release NÃO contêm arquivos do jogo, código do jogo, saves, caches ou DLLs proprietárias.**
> Você precisa fornecer a sua própria cópia legal de `game_scarlett_master.exe` (Xbox Series). As DLLs oficiais (Direct3D 12 Agility SDK, DLSS, Streamline, MFG-Unlocker, FidelityFX FSR, XeSS e SDL3) são baixadas diretamente dos fabricantes pelo instalador com **verificação SHA-256 e assinatura Authenticode**.

---

## Instalação Fácil (3 passos — sem precisar compilar)

1. **Baixe** `super-vodka-win64.zip` e `SHA256SUMS.txt` na aba **[Releases](https://github.com/jocost4/super-vodka/releases)**.
2. **Extraia** o ZIP em uma pasta fora da pasta do jogo (ex.: `C:\Jogos\SuperVodka`) e dê dois cliques em **`Instalar-SuperVodka.cmd`**.
   - O instalador faz tudo sozinho:
     - Detecta sua placa de vídeo (**NVIDIA RTX** ou **AMD Radeon**) e a **VRAM real**.
     - Pede para você selecionar o **`game_scarlett_master.exe`**.
     - Permite escolher perfil (`Series S` / `Series X`), resolução e Frame Generation.
     - Baixa e valida (SHA-256) as DLLs oficiais certas para a sua GPU.
     - Ativa modo portátil (`vodka-portable.txt`), gera **`Jogar-SuperVodka.cmd`** e cria atalho na Área de Trabalho (opcional).
     - Verifica o tamanho do **Pagefile (arquivo de paginação)** do Windows e oferece rodar o pré-aquecimento de shaders.
3. **Abra `Jogar-SuperVodka.cmd`** (ou o atalho **SuperVodka** na Área de Trabalho) e jogue!

> [!TIP]
> Para conferir a integridade do download antes de extrair (no PowerShell):
> ```powershell
> Get-FileHash -Algorithm SHA256 .\super-vodka-win64.zip
> ```

---

## Requisitos

| Componente | Requisito |
| --- | --- |
| **Sistema** | Windows 10 ou 11 x64 |
| **CPU** | x86-64-v3 com AVX2 (AMD Ryzen 1000+ / Intel 4ª gen+) |
| **GPU** | **NVIDIA RTX** ou **AMD Radeon RX 6000+ (RDNA 2/3/4)** com **≥ 8 GB de VRAM** |
| **API** | Direct3D 12 com Enhanced Barriers, SM 6.6, Resource Binding Tier 3, Wave32 e DXR |
| **RAM / Pagefile** | 16–32 GB RAM recomendados + **Pagefile de 16–32 GB no SSD** |

> [!WARNING]
> O SuperVodka reserva cerca de **20 GB de memória virtual (Commit)** durante a gameplay. Se o Windows mostrar aviso de memória do sistema baixa mesmo sobrando RAM física, aumente o **arquivo de paginação (Pagefile)** para *Gerenciado pelo sistema* ou `16–32 GB` fixo no SSD.

---

## NVIDIA vs AMD — O que muda?

O motor detecta automaticamente `Vendor::Nvidia` ou `Vendor::Amd` (`Rdna2` / `Rdna3` / `Rdna4`). Recursos exclusivos da NVIDIA (DLSS, Ray Reconstruction e NVAPI `op98`) desligam sozinhos em placas AMD sem causar crash.

| Recurso | NVIDIA RTX | AMD Radeon (experimental) |
| --- | --- | --- |
| **Upscaler** | `dlss` (padrão) ou `xess` / `fsr` | **`fsr`** ou **`xess`** (ajustar no `F10`) |
| **Frame Generation** | **XeSS FG 2x** (padrão no instalador) ou DLSS FG (`F10`) | Comece **Desligado**; pode testar **XeSS FG 2x** ou FSR FG |
| **Ray Reconstruction** | `LARP_RR=0` em 8 GB VRAM (troque para `1` em 12+ GB) | Desativado automaticamente |
| **NVAPI `op98` (BLAS)** | Ativo automaticamente | Desativado automaticamente |
| **Shader de vidro em RX 6000/9000** | Não se aplica | Se travar ao compilar, descomente `LARP_AMD_GLASS_PREPASS=0` no `Jogar-SuperVodka.cmd` |
| **Pasta `cache/`** | Própria da NVIDIA | **Nunca reutilize** o `cache/` de uma NVIDIA em uma Radeon |

### Dicas rápidas para AMD
1. No primeiro boot, use **Frame Generation desligado** e pressione **`F10`** para selecionar **Upscaler = FSR** ou **XeSS**.
2. Se quiser testar Frame Generation depois que entrar no mundo estável, habilite `LARP_XESS_FG=2` no `Jogar-SuperVodka.cmd` (ou escolha no `F10`).
3. Em GPUs RX 6000 / RX 9000, se houver travamento durante compilação de shaders de vidro de carros, abra o `Jogar-SuperVodka.cmd` no Bloco de Notas e remova o `rem ` da linha `set "LARP_AMD_GLASS_PREPASS=0"`.

---

## Novidades e otimizações do SuperVodka

### Novidades da v0.9.4

- **`LARP_SR_SEED_65K`** (ativo por padrão): amplia o wrap do RNG de reflexos de `64` para `65.536` frames em `pass_sr_frame_begin` (`title+0x22af90`), reduzindo flicker/cintilação periódica em pisos brilhantes e espelhos sem DLSS Ray Reconstruction.
- **`LARP_DISTANCE_BLUR`:** escala apenas as duas taxas de difusão atmosférica (`+0xB5C`/`+0xB68`) do Scattering CB A (`title+0x545f66c`), deixando neblina, água e depth of field intactos (ex.: `0.35` no perfil recomendado, `0`/`off` desliga).
- **`LARP_COLOUR_GRADING`:** toggle limpo (`0`/`off`) para desligar o colour grading do timecycle (tint/saturação, white balance/colour wheels e tint azul de visão noturna em `postfx_low_light_fill`) mantendo ACES tone mapping e modo foto.
- **Correção do denoiser espacial em reflexos full-res (`LARP_FULL_REFLECTIONS=1`):** zera `0x146B4DF58` a cada frame em `pass_sr_frame_begin` para usar o caminho `Upscale*` + `TemporalResolveOpaque` de tamanho cheio em vez do filtro espacial `8×8` de meia resolução.
- **`LARP_QUEUE_COALESCE=1` e `texture_sharpness = sharp`:** agrupamento seguro de submissões na fila (padrão no launcher) e nitidez de textura `sharp` recomendada em `settings.ini`.

### Novidades da v0.9.3

- **`LARP_HAIR_SHARP`:** cabelo nítido em 1 px sob DLSS (redireciona `1024.0f → 512.0f` em `VS_HairStrandGeometry` dobrando a cobertura IGN em `PS_HairStrandVBuffer`) + bypass limpo do `TiledHairBlur` pós-upscale (`title+0x7a061f`).
- **`LARP_STREAM_MIP_REACH`:** alcance de streaming de texturas acompanhando o `upscaler_lod_bias` via $r^2 = \mathrm{clamp}(W_{\text{render}}/W_{\text{display}}, 0.5, 1.0)^2$ sem funções transcendentais (com recuo automático sob pressão de VRAM).
- **`LARP_GI_SEED_65K`:** amplia o wrap do RNG dos probes de iluminação global de `32` para `65.536` frames (`title+0x22a4a0`), eliminando flicker/pulso em interiores e estantes.
- **`LARP_XMA_CACHE`:** cache XMA → PCM em RAM (Clock O(1), `RwLock::try_read()`) + disco assíncrono com integridade BLAKE3 (`LXPCM001`), incluindo gravação imediata em `Xma::disable`.
- **`LARP_PSO_EVICT_MAX`:** despejo Clock O(1) de PSOs gráficos/mesh frios com recarga transparente e telemetria `info` (`total_evicted`, `total_reloaded`).
- **Otimizações de shaders e CPU:** melhorias em `sun_leaf_alpha.hlsli` e `trace_shadow_rays.hlsli` (`Load2` agrupado, deduplicação de índices, remoção de `sqrt`/`div` mortos), workers de background offload livres em todas as CPUs (`placement.rs`), e tuning `thin` para CPUs ≤ 12T (`LARP_THIN_THREADS=4`, `LARP_THIN_BACKGROUND_MAX=2`, `LARP_THIN_ADAPTIVE_SHED=1`).

Além de toda a base do **VODKA v0.9.2** (`larp`), este fork inclui:

- **Motor e CPU (portado do PengVIn com otimizações matemáticas):**
  - `pose_locks`: fast-path CAS sem contenção em nós de pose ignorados e checagem pré-TLS para `WAIT`/`WAKE`.
  - `water_order`: ordenação segura de escritas de água entre rotações + cache de leitores.
  - `spin_fixes`: TTAS em `sysCriticalSectionToken::Lock`, `pause` em `MPMC_POP` e slabs TLS de 8 KiB sem atômicos no `g_frameheap` (encadeado direto no `frameheap_flip` para preservar o `heapfeed`).
  - `engine_guards`: proteções `entity_lookup`, `async_job_pool` (divisão exata substituída por recíproco de Barrett), `ccd_pair_lookup` e `skeleton_bone_lookup`.
- **GPU, Shaders e Ray Tracing:**
  - `LARP_NATIVE_HALF` (SM 6.6 half nativo + peepholes de empacotamento/desempacotamento e ponte `v_fma_mix*`).
  - Regras `div_f32`, `lds_batch`, `bounded_loops`, `hit_probes` fallback e `hit_sun` slope-bias.
  - NVAPI `op98` (vertex fetch nativo de triângulos RT e elisão de cópias BLAS em placas NVIDIA).
  - Resolve temporal de GI indireta (`34fb51b8`), pass final de motion blur (`6318f669`), barreiras agrupadas e alocação `Sparse::span` fora do lock.
  - `LARP_PHOTO_COPY_FROM_RT` (corrige readbacks lineares do modo foto).
  - `LARP_D16_BIAS` (escala de bias `D16_S8` para paridade com `D24_UNORM_S8_UINT`).
  - Nitidez de imposters (`LARP_SHARP_IMPOSTERS`) acompanhando o `upscaler_lod_bias()`.
- **VRAM, Streaming e Frame Gen:**
  - Recuperação de prioridade WDDM (`LARP_RESIDENCY_RECLAIM`), drenagem rápida de heaps frios e alívio sob pressão de VRAM.
  - `DStorage` sequential read-ahead prefetch (`LARP_DSTORAGE_PREFETCH`) e reclaim de cache zlib.
  - Correção de tamanho de profundidade e lifetime zero-copy no **XeSS FG**, pausa automática ao perder foco e `submitahead` early-drain.
  - Tuning de agendamento de threads (`LARP_THIN_SPIN_US=50`, `LARP_SUBRENDER_TARGETED_WAKE=1`, `LARP_SUBRENDER_LATE_PRODUCER=1`).
- **Áudio, Vídeo (Bink) e UX:**
  - Proteção de prioridade das threads de decode/áudio do **Bink** (TVs e cutscenes) contra starvation em CPUs homogêneas (`LARP_BINK_PRIORITY`).
  - Otimizações AVX2/zero-alloc no decoder XMA e `gameinput`.
  - Menu de pausa nativo **"Desligar console"** integrado ao `fwui`.

> [!NOTE]
> O binário de Release é compilado com **`-C target-cpu=x86-64-v3`** (AVX2 + FMA) para rodar com segurança em qualquer CPU moderna (AMD Ryzen 1000+ ou Intel 4ª gen+).

---

## Atalhos dentro do jogo

| Tecla | Função |
| --- | --- |
| **F9** | Alternar overlay de desempenho (compacto / completo / desligado) |
| **F10** | Abrir menu de configurações (**Graphics**, **Display**, **Controls**, **Key bindings**, **DualSense**, **Advanced**) |
| **F11** | Ocultar/dispensar alertas de desempenho |
| **F5** | Alternar temporariamente para controles a pé |
| **F6** | Travar/destravar o cursor |
| **F7** | Alternar câmera (primeira/terceira pessoa, quando ativada) |
| **F8** | Alternar auto-centralização da câmera veicular |
| **Alt + Enter** | Alternar tela cheia sem bordas |

### Principais variáveis de ambiente (em `Jogar-SuperVodka.cmd`)

| Variável | Descrição |
| --- | --- |
| `LARP_RESOLUTION` | Resolução de saída (ex.: `1920x1080`, `2560x1440`, `3440x1440`) |
| `LARP_FRAME_RATE` | Limite de FPS base (padrão `60`) |
| `LARP_XESS_FG` | `2` ativa XeSS Frame Generation 2× (NVIDIA ou AMD) |
| `LARP_RR` | `1` ativa Ray Reconstruction (somente NVIDIA; recomendado em 12+ GB VRAM) |
| `LARP_AMD_GLASS_PREPASS` | `0` desativa shader de vidro em GPUs AMD que travem ao compilar |
| `LARP_AUDIO_MMCSS` | `1` ativa MMCSS para áudio estável |
| `LARP_THIN_SPIN_US` | Tempo de spin dos workers `thin` antes de dormir (padrão `50`) |
| `LARP_SUBRENDER_TARGETED_WAKE` | `1` acorda workers direcionados no subrender |
| `LARP_SUBRENDER_LATE_PRODUCER` | `1` prioriza produtor atrasado no subrender |
| `LARP_HITCH_MS` | Limiar (ms) para registrar engasgos no `vodka.log` |

Para ver as variáveis avançadas de diagnóstico e tuning, consulte [docs/](docs/).

---

## Compilar do código-fonte (Avançado)

Se preferir compilar você mesmo:

### Pré-requisitos
- [Rust](https://rustup.rs) (toolchain em `rust-toolchain.toml`)
- Visual Studio Build Tools com carga **Desktop development with C++** + Windows SDK
- DirectX Shader Compiler (`dxc.exe`) x64

### Opção A — Automática pelo instalador
```powershell
git clone https://github.com/jocost4/super-vodka.git
cd super-vodka
.\Instalar-SuperVodka.cmd
```
Sem `vodka.exe` na pasta, o instalador compila automaticamente com `-C target-cpu=x86-64-v3`, copia `vodka.exe` + `shader-replace\` para `..\SuperVodka-Run`, baixa as DLLs da sua GPU e gera o `Jogar-SuperVodka.cmd`.

### Opção B — Manual (ou otimizada para a SUA CPU com `-C target-cpu=native`)
```powershell
# Build portatil (funciona em qualquer CPU x86-64-v3 / AVX2):
$env:RUSTFLAGS = "-C target-cpu=x86-64-v3"
cargo build --release --bin vodka

# Ou build otimizada exclusivamente para a CPU onde foi compilada:
# $env:RUSTFLAGS = "-C target-cpu=native"
# cargo build --release --bin vodka
```
Depois, ao copiar `target\release\vodka.exe`, copie **sempre** a pasta `target\shader-replace\` junto para `<pasta-de-execucao>\shader-replace\`.

> [!CAUTION]
> **Não envie** um `vodka.exe` compilado com `-C target-cpu=native` para outro PC com CPU mais antiga ou de arquitetura diferente — ele pode fechar com erro de instrução ilegal (`0xC000001D`). Para compartilhar, use sempre `x86-64-v3`.

---

## Licença e créditos

**SuperVodka** é licenciado sob **GPL-3.0-or-later** (veja [LICENSE](LICENSE) e a [Seção 6 da GPLv3](https://www.gnu.org/licenses/gpl-3.0.html#section6)). Código de terceiros mantém seus avisos originais. Cada release binária é publicada junto ao código-fonte correspondente completo neste repositório.

Baseado em **[VODKA](https://vodka.build/)** (por **skuza**, espelho oficial [git.gtahub.st/skuza/vodka](https://git.gtahub.st/skuza/vodka)) e nos seguintes projetos e contribuidores:

- **VIctory**, by Marvisak and contributors, provides the original Xbox Series compatibility layer. [VIctory](https://github.com/Marvisak/VIctory).
- **XCL**, by ivall and contributors, served as a reference for title behavior. The resulting fixes were written in VIctory's code. [XCL](https://github.com/ivall/xcl).
- **[@frizzynero](https://github.com/nerofrizzy)** (GitHub nerofrizzy) contributed the ideas and implementation behind the shader cache write fallback and opt-in sun-shadow tile packing adapted from [Whiskey v0.1.1](https://github.com/nerofrizzy/Whiskey/releases/tag/v0.1.1).
- **[oVolkra](https://github.com/skuza-oss/vodka/pull/991)** corrected the layout of 3D texture mip levels across depth blocks in VODKA and [LarpCity](https://github.com/larpcity/larp/pull/4123).
- **[wh0am-i](https://github.com/skuza-oss/vodka/pull/1314)** contributed the design for retaining warm pipeline lists across configurations.
- **[borxR](https://github.com/skuza-oss/vodka/pull/1324)** contributed save read size checks.
- **[YCX81](https://github.com/skuza-oss/vodka/pull/1327)** contributed launcher diagnostics for fatal missing imports.
- **[CreativeNa](https://github.com/skuza-oss/vodka/issues/1323)** reported a compiler compatibility problem in two replacement shaders.
- **[VGLALALA](https://github.com/VGLALALA/vodka-rdna/pull/63)** identified five pixel shaders for the optional Radeon discard workaround.
- **[joshdude/PengVIn](https://git.gtahub.st/joshdude/PengVIn)** (GPL-3.0-or-later) provided the basis for Linux PCIe and Resizable BAR diagnostics, log search that ignores ANSI escape sequences, the sharded texture layout cache, and the spin/pose/water/engine-guard concepts adapted into SuperVodka.
- **[larp-more-better](https://github.com/larp-more-better/larp-more-better)** (GPL-3.0-or-later): **EmanuelErnesto** provided single-pass mip-0 detiling and direct plain-file DirectStorage reads (larp-more-better PR #219). VODKA also adapted v0.6.3's small-buffer packing, streaming category floors and graphics presets (the latter also from recompdev/tequila v0.3.0, `49973e7`). Later ports include resource cleanup, frame timing and descriptor waits from v0.8.0.
- **[larpalpatin/LarpCeption](https://github.com/larpalpatin/LarpCeption)** v2 (REA's `super4-gpu-only`, `35bfab6`, GPL-3.0-or-later) originated dynamic LPT scheduling with ready-phase hoisting, the lighting splits and the phase 11 scene/water/SSR split. VODKA adapted this work via **[cuddlyblanket/larp-frontier](https://git.gtahub.st/cuddlyblanket/larp-frontier)** and larp-more-better. See [Frontier's credits](https://git.gtahub.st/cuddlyblanket/larp-frontier/src/commit/2d1a38811dfb9806b04db75a51a4eaf5ba389fcc/CREDITS.md).
- **[mythical](https://git.gtahub.st/cuddlyblanket/larp-frontier/commit/96e6ddc141e05df91d8282e8d45e2327834d3d66)** wrote the screen-space reflection ray pre-pass and idle LDS read rules in larpcity/larp #4059 (GPL-3.0-or-later). VODKA adapted the rules in `whole.rs` and `idle_lds_reads.rs` via Frontier, SousaTrashBin/larp (`959b4f0`) and [VGLALALA/vodka-rdna #39](https://github.com/VGLALALA/vodka-rdna/pull/39).
- **[MrEikka/jaxe](https://git.gtahub.st/MrEikka/jaxe)** provided the XeSS frame generation port's source (`crates/jaxe-gpu/src/xefg.rs`, GPL-3.0), cube range checks via ByBogdy and half-float rounding and tests (`735b23a27d`, ported by @notgoodatstocks in #4879).
- **[ka1qux/Clancy](https://github.com/ka1qux/clancy-larp)** provided the translation manifest framework, per-profile output digests and script frame layout. **LinkoArts** contributed the entity search recovery used by the script guard.
- **[megafist-dragon](https://github.com/skuza-oss/vodka/pull/468)** contributed local shadow rules via recompdev/tequila. [Frontier credits affluentlizard](https://git.gtahub.st/cuddlyblanket/larp-frontier/commit/d46b4937e5addbca2390cfe41917d8e7376a2a9c) for its related plain-visibility shadow atlas fix. VODKA packs visibility and class together and uses the filter normalization from [Zedjones](https://github.com/skuza-oss/vodka/pull/4057).
- **[iws322112](https://github.com/larpcity/larp/pull/183)** contributed the facial animation shader adapted via lucasreis1 and vodka-rdna #51.
- **[geektechniquestudios](https://github.com/larpcity/larp/pull/2998)** developed the fog tile bounds fix, ported to VODKA by **[rinsrevenge](https://github.com/skuza-oss/vodka/pull/404)**.
- **Darner**, by TrustNo1 and contributors, provided mouse and keyboard bindings, 1:1 mouse look, map and menu hooks, and post-processing shader/hook strips (`depth_of_field`, `vignette`, `aim_vignette`, `dark_edges`, originally by way of VIda and ZiZc3's VI-Patch) ported from `v2026.12.04.01`. Darner also provided the benchmark baseline. [Darner](https://git.gtahub.st/TrustNo1/Darner).
- **larp (CNF build)** and its contributors provided the direct source base for this fork. Upstream author [roystonfernz21](https://github.com/roystonfernz21).
- **Community Enhanced larp** (`gamingwithhomie/larp`) and its contributors provided several ported correctness, stability, performance, and screen-effect toggles. [gamingwithhomie/larp](https://github.com/gamingwithhomie/larp).
- **VI-Ultrawide**, by outcome, provides ultrawide and any-resolution support with a scaled HUD (v0.1.9, built in as `crates/larp-ultrawide`). [outcome/VI-Ultrawide](https://github.com/outcome/VI-Ultrawide).
- **Universal MFG-Unlocker** (`dashdogy/MFG-Unlocker`), downloaded on demand with pinned SHA-256 verification by `scripts/get-runtimes.ps1`, unlocks native Streamline DLSS Frame Generation on RTX 20/30/40 GPUs. [dashdogy/MFG-Unlocker](https://github.com/dashdogy/MFG-Unlocker).
- **OceanDrive**, by SpaYco and contributors (GPL-3.0), provided async depth-tested geometry / depth-only / shadow / quad-mask PSO compilation, slow PSO stall diagnostics, Series S native TAAU upscaler fallback, and automatic NVIDIA shader-heap profile setup. [OceanDrive](https://oceanport.site/SpaYco/OceanDrive).
- **Upstream `larpcity/larp`** contributors (GPL-3.0-or-later) provided dozens of ported CPU/GPU/DXR/shader/correctness improvements. [larpcity/larp](https://github.com/larpcity/larp).
- **GIMZZY** (`GimzzyLarpSrcV3.0.0`, GPL-3.0-or-later) provided the audio crackling fix suite, RAM/VRAM leak & settle-hitch cures, GPU overlap/RT improvements, and `larp-shader` passes (`meshexact`, `interphigh`, `f16native`).
- **[Chris346logo/dualsense-ps5-parity](https://github.com/Chris346logo/dualsense-ps5-parity)** 1.3 (GPL-3.0-or-later) provided the DualSense haptics, controller speaker, engine haptics, rumble and trigger work.
- **twinsticks** integrated and extended it for VODKA: Bluetooth haptics, touchpad, light bar, button remapping, prompts that follow the device in use and the low-memory reservation.
- **lobomfz** documented the light bar's effect target and the haptics mix group (VIctory-xmem #273). **vingt-2/dualsense-companion** (MIT), **egormanga/SAxense** and **Nielk1's TriggerEffectGenerator** informed the Bluetooth audio and trigger formats.
- **DropItLikeItsHot** (DILIH, `RicerBoy/DropItLikeItsHot`, GPL-3.0-or-later) provided `LARP_FILLED_LEVELS` (`#764`) and `DILIH_CULL_FIRST` (`cullwatch`), ported as `cullfirst` (`LARP_CULL_FIRST`).
- **MiniXS** (`Androtim/MiniXS`, GPL-3.0-or-later) and **Boxon** (`CaullenOmdahl/Boxon`, GPL-3.0-or-later) provided the `descriptor::remake` / `with_host_or_pending` fixes (`#469`/`#471`), 64-way address-striped `watch.rs`, 4 KiB dirty tracking, 2 MiB `cold_skip`, hybrid `frame.rs` spin-sleep, and dynamic MMCSS `"Games"` worker boost (`MiniXS #482`).
- **[recompdev/Tequila](https://github.com/recompdev/tequila)** (GPL-3.0-or-later) contributed scheduling, pipeline retention, long-frame diagnostics, and the temporal GI resolve basis.
