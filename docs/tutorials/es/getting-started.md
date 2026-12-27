# Tu primer grafo en AIngle Studio

[English](../getting-started.md) · [AIngle](../../../README.md)

**¿Qué mide la estación 1?** Encuentra la respuesta entre las siete afirmaciones RDF que incluye Studio y compruébala con una segunda estación. La prueba es de lectura. Solo necesitas Docker con contenedores Linux y un navegador en el mismo equipo. Puedes empezar sin compilar Rust, crear una cuenta, instalar un modelo ni importar datos.

## 1. Arranca Studio

Copia esta línea completa en una terminal. La primera vez, Docker descarga Studio y Córtex juntos para Linux AMD64 o ARM64.

```sh
docker run -d --name aingle-studio --init --read-only --cap-drop ALL --security-opt no-new-privileges --tmpfs /tmp:mode=1777,size=64m -p 127.0.0.1:48188:48188 -v aingle-studio-data:/data apilium/aingle-studio:0.13.0
```

Comprueba el arranque con `docker ps --filter name=aingle-studio`. Cuando veas `healthy`, abre [Studio en este equipo](http://127.0.0.1:48188/). Mantén el puerto en la interfaz local. Otros procesos del mismo equipo pueden leer el ejemplo.

## 2. Sigue una relación

1. Busca **AIngle Lab** en el **Explorador**. Dos flechas con la etiqueta `contains` apuntan a **Station 1** y **Station 2**.
2. Selecciona **Station 1** y pulsa **Centrar y explorar** en el inspector. En una pantalla pequeña, desplázate por el inspector si hace falta.
3. Sigue la flecha `reads`. Apunta a **Temperature**. Cambia a **Tabla** para ver la misma relación en una fila.

El sujeto es la estación 1, el predicado es `reads` y el objeto es el texto `Temperature`. El grafo indica qué mide la estación. El ejemplo no contiene mediciones en tiempo real.

## 3. Comprueba el resultado

Vuelve a cargar [el explorador](http://127.0.0.1:48188/) y repite la prueba con **Station 2**. Debes encontrar **Pressure**.

| Sujeto | Predicado | Objeto |
| --- | --- | --- |
| `urn:studio:station1` | `urn:studio:reads` | `"Temperature"` |
| `urn:studio:station2` | `urn:studio:reads` | `"Pressure"` |

La muestra es un índice registrado de solo lectura. Para guardar cambios propios, abre **Mi grafo** y registra una identidad autorizada. En [revisiones firmadas y testigos opcionales](../../../crates/aingle_cortex/WITNESSES.md) puedes consultar qué firma el nodo y cómo otros pares pueden atestiguar su historial.

## Detener y volver a entrar

Usa `docker stop aingle-studio` para detenerlo y `docker start aingle-studio` para volver a entrar. El volumen `aingle-studio-data` se conserva aparte del contenedor. Protégelo y haz una copia antes de actualizar.

- **El nombre ya existe** — revisa `docker ps -a --filter name=aingle-studio`. Si ya tienes un contenedor detenido, arráncalo.
- **El puerto 48188 está ocupado** — comprueba con `docker ps` si tienes otra instancia de Studio, incluida una de Compose. Si es tuya, puedes abrirla. Los dos métodos usan volúmenes distintos por defecto.
- **La página no abre** — usa la dirección local indicada arriba y revisa `docker logs --tail 50 aingle-studio`. Espera a que termine el arranque antes de volver a probar.

Para compilar el motor por separado, sigue las [instrucciones de AIngle](../../../README.md#getting-started).
