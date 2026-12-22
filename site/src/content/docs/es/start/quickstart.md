---
title: Inicio rápido
description: Configura OpenChef, ejecuta un paso verificado y luego una cadena planificada y revisada.
---

:::note[Aún no publicado]
La primera versión de OpenChef (v0.1) viene en camino. Mientras llega no hay paquetes: compílalo
desde el código fuente con `cargo install --git https://github.com/ugurboz/openchef --locked openchef`
(necesitas [Rust](https://rustup.rs) y `git`). Los comandos siguientes funcionarán a partir de ese lanzamiento.
:::

## 1. Crea la configuración

```sh
openchef init
```

`init` busca los CLI de agentes en tu `PATH` (`claude`, `codex`, `agy`, `opencode`, `cursor-agent` y otros que hablan ACP), comprueba el estado
de su sesión, pregunta qué plan tiene cada cuenta y escribe `~/.openchef/config.toml` con un
grupo por suscripción y unos pocos agentes por grupo. También pregunta si OpenChef puede leer
las sesiones de tus CLI para consultar el uso del plan ([sondeos de cuota](../../concepts/quota/)).

Previsualiza el archivo sin escribirlo o responde las preguntas mediante flags:

```sh
openchef init --dry-run
openchef init --plan claude=max --plan codex=plus --quota-probes on
```

Luego comprueba que todo esté listo para usarse:

```sh
openchef doctor
```

## 2. Dile a Chef qué quieres

Dentro de una carpeta de proyecto (un repositorio de git o cualquier carpeta), inicia la TUI:

```sh
openchef
```

Hablas con Chef, el agente líder. Hace él mismo los arreglos pequeños en tu carpeta y
reparte el trabajo más grande a los demás agentes. Dile qué necesitas:

```text
add a --verbose flag to the CLI
```

OpenChef arranca su demonio si no está corriendo. Chef ejecuta una petición pequeña y clara como
una tarea de un solo paso y pasa con ella el comando de pruebas del proyecto; una más grande, o
una que pidas ver antes ("planifícalo primero"), obtiene un plan. El trabajo ocurre en un
worktree sobre una nueva rama `openchef/<task>`, así que tu copia de trabajo no se toca mientras
corre. Cuando el agente termina, OpenChef ejecuta la comprobación por su cuenta: si falla,
regresa a la misma sesión del agente como su siguiente turno; si pasa, se confirma en la rama
de la tarea.

Sin la TUI, lo mismo funciona desde el shell:

```sh
openchef chat "add a --verbose flag to the CLI"
```

Cerrar la TUI solo la desconecta. El trabajo sigue corriendo en el demonio:

```sh
openchef status            # tasks and their state
openchef logs <task> -f    # follow the events again
openchef cancel <task>     # stop it
openchef -c                # reopen this folder's last conversation with Chef
```

## 3. Planifica, aprueba y revisa

Pide un plan cuando quieras ver el trabajo antes de que empiece, o di "ten cuidado" cuando un
error saldría caro (revisión más profunda, agentes más potentes):

```text
add rate limiting to the public API; plan it first
```

Un agente planificador lee el repositorio en modo de solo lectura y propone hasta siete pasos,
cada uno con sus archivos, comando de verificación e importancia; para trabajo importante, un
agente de otro proveedor critica el plan primero. El plan se abre en un recuadro de la TUI,
donde lo apruebas, lo editas en tu editor o le dices a Chef qué cambiar. Desde el shell:

```sh
openchef plan <task>            # read the plan
openchef plan edit <task>       # change it in $EDITOR
openchef plan approve <task>    # run it
openchef plan reject <task> "too broad"
```

Cada paso aprobado se implementa, se verifica y, según su importancia, lo revisa un agente de un
proveedor distinto ([revisión y debate](../../concepts/review/)).

## 4. Responde a los agentes

Cuando un agente pide un permiso que tus reglas no resuelven, o te hace una pregunta, la
solicitud espera en una única cola:

```sh
openchef approvals
openchef approve <id>
openchef deny <id> "use the existing helper instead"
openchef answer <id> "yes, keep the old flag as an alias"
```

Las solicitudes sin respuesta se deniegan tras 15 minutos.

## 5. Recoge el resultado

Cuando una tarea está terminada y verificada, Chef la fusiona en tu rama por su cuenta y te
cuenta qué cambió (`[chef] merge = "auto"`, el valor por defecto). Tu rama recibe commits
limpios, nunca uno por paso. Configura `[chef] merge = "ask"` en `config.toml` para integrar el
trabajo manualmente:

```sh
git log --stat main..openchef/<task>
openchef merge <task>
openchef report <task>     # steps, checks, reviews, approvals
```

`merge` rechaza cambios sin confirmar en archivos rastreados y aborta limpiamente ante un
conflicto. En una carpeta sin git, el trabajo aterriza en la propia carpeta y
`openchef undo <task>` lo revierte.
