#!/usr/bin/env python3
"""Generate the colour emoji atlas used by OrbytOS (EmojiKit).

Each emoji is rasterised from the system colour emoji font into two RGBA bitmaps
(20 px and 40 px). The bitmaps go DEFLATE-compressed to `crates/orbyt-gfx/src/emoji.deflate` and the table
(codepoint, category, Spanish name + search keywords) to `emoji_data.rs`.

Only single-codepoint emoji are included, so any OrbytOS text field can store an emoji
as one `char` (U+FE0F variation selectors are ignored when drawing)."""

import zlib
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parent.parent
OUT_RS = ROOT / "crates" / "orbyt-gfx" / "src" / "emoji_data.rs"
OUT_BIN = ROOT / "crates" / "orbyt-gfx" / "src" / "emoji.deflate"
FONT_CANDIDATES = [
    "C:/Windows/Fonts/seguiemj.ttf",
    "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
]
SIZES = (20, 40)

CATEGORIES = [
    "Caras",
    "Personas",
    "Animales",
    "Comida",
    "Actividades",
    "Viajes",
    "Objetos",
    "Símbolos",
]

E = {
    "Caras": [
        ("😀", "cara sonriente feliz"), ("😃", "sonrisa ojos grandes"), ("😄", "sonrisa ojos alegres"),
        ("😁", "sonrisa radiante dientes"), ("😆", "risa ojos cerrados"), ("😅", "risa sudor nervios"),
        ("🤣", "revolcarse de risa"), ("😂", "lagrimas de risa jaja"), ("🙂", "sonrisa leve"),
        ("🙃", "cara al reves"), ("😉", "guiño"), ("😊", "sonrojado contento"), ("😇", "angel aureola"),
        ("🥰", "enamorado corazones"), ("😍", "ojos de corazon amor"), ("🤩", "estrellas asombro"),
        ("😘", "beso corazon"), ("😗", "beso"), ("😚", "beso ojos cerrados"), ("😙", "beso sonrisa"),
        ("😋", "delicioso lengua"), ("😛", "lengua fuera"), ("😜", "guiño lengua loco"),
        ("🤪", "cara loca"), ("😝", "lengua ojos cerrados"), ("🤑", "dinero"), ("🤗", "abrazo"),
        ("🤭", "mano en la boca"), ("🤫", "silencio shh"), ("🤔", "pensando duda"),
        ("🤐", "boca cremallera"), ("🤨", "ceja levantada sospecha"), ("😐", "neutral"),
        ("😑", "sin expresion"), ("😶", "sin boca"), ("😏", "sonrisa picara"), ("😒", "aburrido molesto"),
        ("🙄", "ojos en blanco"), ("😬", "mueca"), ("🤥", "mentiroso pinocho"), ("😌", "aliviado"),
        ("😔", "pensativo triste"), ("😪", "sueño"), ("🤤", "babeando"), ("😴", "durmiendo zzz"),
        ("😷", "mascarilla enfermo"), ("🤒", "termometro fiebre"), ("🤕", "venda herido"),
        ("🤢", "nauseas"), ("🤮", "vomitando"), ("🤧", "estornudo"), ("🥵", "calor"), ("🥶", "frio"),
        ("🥴", "mareado"), ("😵", "aturdido"), ("🤯", "explota cabeza"), ("🤠", "vaquero"),
        ("🥳", "fiesta celebracion"), ("😎", "gafas de sol guay"), ("🤓", "empollon gafas"),
        ("🧐", "monoculo"), ("😕", "confundido"), ("😟", "preocupado"), ("🙁", "triste leve"),
        ("😮", "boca abierta sorpresa"), ("😯", "sorprendido"), ("😲", "asombrado"), ("😳", "sonrojado avergonzado"),
        ("🥺", "suplicando ojos"), ("😦", "ceño boca abierta"), ("😧", "angustiado"), ("😨", "miedo"),
        ("😰", "ansiedad sudor"), ("😥", "decepcionado aliviado"), ("😢", "llorando lagrima"),
        ("😭", "llanto fuerte"), ("😱", "grito miedo"), ("😖", "confuso"), ("😣", "perseverante"),
        ("😞", "decepcionado"), ("😓", "sudor frio"), ("😩", "cansado agotado"), ("😫", "fatigado"),
        ("🥱", "bostezo"), ("😤", "triunfo resoplido"), ("😡", "enfadado rojo"), ("😠", "enfado"),
        ("🤬", "insultos"), ("😈", "diablo sonrisa"), ("👿", "diablo enfadado"), ("💀", "calavera"),
        ("💩", "caca"), ("🤡", "payaso"), ("👹", "ogro"), ("👻", "fantasma"), ("👽", "extraterrestre alien"),
        ("🤖", "robot"), ("😺", "gato sonriente"), ("😸", "gato risa"), ("😻", "gato enamorado"),
        ("🙈", "mono no ver"), ("🙉", "mono no oir"), ("🙊", "mono no hablar"),
    ],
    "Personas": [
        ("👋", "hola saludo mano"), ("🤚", "dorso mano"), ("✋", "mano alto"), ("🖖", "saludo vulcano"),
        ("👌", "ok perfecto"), ("🤌", "dedos juntos"), ("🤏", "pellizco poco"), ("✌", "victoria paz"),
        ("🤞", "dedos cruzados suerte"), ("🤟", "te quiero"), ("🤘", "rock cuernos"), ("🤙", "llamame"),
        ("👈", "señala izquierda"), ("👉", "señala derecha"), ("👆", "señala arriba"), ("👇", "señala abajo"),
        ("☝", "indice arriba"), ("👍", "pulgar arriba me gusta bien"), ("👎", "pulgar abajo no me gusta"),
        ("✊", "puño"), ("👊", "puñetazo"), ("🤛", "puño izquierda"), ("🤜", "puño derecha"),
        ("👏", "aplausos"), ("🙌", "manos arriba celebrar"), ("👐", "manos abiertas"), ("🤲", "palmas"),
        ("🤝", "apreton de manos acuerdo"), ("🙏", "rezar gracias por favor"), ("✍", "escribir"),
        ("💅", "uñas"), ("🤳", "selfie"), ("💪", "biceps fuerza"), ("🦾", "brazo mecanico"),
        ("👀", "ojos mirar"), ("👁", "ojo"), ("👅", "lengua"), ("👄", "boca labios"), ("🧠", "cerebro"),
        ("👶", "bebe"), ("🧒", "niño"), ("👦", "chico"), ("👧", "chica"), ("🧑", "persona"),
        ("👨", "hombre"), ("👩", "mujer"), ("🧓", "persona mayor"), ("👴", "abuelo"), ("👵", "abuela"),
        ("👮", "policia"), ("🕵", "detective"), ("💂", "guardia"), ("👷", "obrero construccion"),
        ("🤴", "principe"), ("👸", "princesa"), ("🎅", "papa noel navidad"), ("🦸", "superheroe"),
        ("🧙", "mago"), ("🧚", "hada"), ("🧛", "vampiro"), ("🧜", "sirena"), ("🧝", "elfo"),
        ("🧞", "genio"), ("🧟", "zombi"), ("💃", "bailarina baile"), ("🕺", "bailarin"),
        ("🚶", "caminar"), ("🏃", "correr"), ("🧘", "yoga meditar"), ("🛌", "cama dormir"),
        ("👪", "familia"), ("💑", "pareja"), ("💏", "beso pareja"), ("🗣", "hablar"), ("👤", "silueta usuario"),
    ],
    "Animales": [
        ("🐶", "perro"), ("🐱", "gato"), ("🐭", "raton"), ("🐹", "hamster"), ("🐰", "conejo"),
        ("🦊", "zorro"), ("🐻", "oso"), ("🐼", "panda"), ("🐨", "koala"), ("🐯", "tigre"),
        ("🦁", "leon"), ("🐮", "vaca"), ("🐷", "cerdo"), ("🐸", "rana"), ("🐵", "mono"),
        ("🐔", "gallina"), ("🐧", "pinguino"), ("🐦", "pajaro"), ("🐤", "pollito"), ("🦆", "pato"),
        ("🦅", "aguila"), ("🦉", "buho"), ("🦇", "murcielago"), ("🐺", "lobo"), ("🐗", "jabali"),
        ("🐴", "caballo"), ("🦄", "unicornio"), ("🐝", "abeja"), ("🐛", "gusano oruga"), ("🦋", "mariposa"),
        ("🐌", "caracol"), ("🐞", "mariquita"), ("🐜", "hormiga"), ("🕷", "araña"), ("🦂", "escorpion"),
        ("🐢", "tortuga"), ("🐍", "serpiente"), ("🦎", "lagarto"), ("🦖", "dinosaurio t-rex"),
        ("🐙", "pulpo"), ("🦑", "calamar"), ("🦐", "gamba"), ("🦀", "cangrejo"), ("🐡", "pez globo"),
        ("🐠", "pez tropical"), ("🐟", "pez"), ("🐬", "delfin"), ("🐳", "ballena"), ("🦈", "tiburon"),
        ("🐊", "cocodrilo"), ("🐅", "tigre"), ("🦓", "cebra"), ("🦍", "gorila"), ("🐘", "elefante"),
        ("🦒", "jirafa"), ("🐪", "camello"), ("🦘", "canguro"), ("🐄", "vaca"), ("🐑", "oveja"),
        ("🐐", "cabra"), ("🦌", "ciervo"), ("🐕", "perro"), ("🐈", "gato"), ("🐓", "gallo"),
        ("🦃", "pavo"), ("🦜", "loro"), ("🦢", "cisne"), ("🦩", "flamenco"), ("🕊", "paloma paz"),
        ("🐇", "conejo"), ("🦔", "erizo"), ("🐾", "huellas"), ("🌵", "cactus"), ("🎄", "arbol de navidad"),
        ("🌲", "pino"), ("🌳", "arbol"), ("🌴", "palmera"), ("🌱", "brote planta"), ("🌿", "hierba"),
        ("☘", "trebol"), ("🍀", "trebol cuatro hojas suerte"), ("🍁", "hoja arce otoño"), ("🍂", "hojas caidas"),
        ("🍄", "seta"), ("💐", "ramo flores"), ("🌷", "tulipan"), ("🌹", "rosa"), ("🥀", "flor marchita"),
        ("🌺", "hibisco"), ("🌸", "flor cerezo"), ("🌼", "flor"), ("🌻", "girasol"), ("🌞", "sol con cara"),
        ("🌝", "luna llena cara"), ("🌙", "luna creciente"), ("🌎", "tierra mundo"), ("🪐", "planeta saturno"),
        ("⭐", "estrella"), ("🌟", "estrella brillante"), ("✨", "destellos brillos"), ("⚡", "rayo"),
        ("🔥", "fuego"), ("🌈", "arcoiris"), ("☀", "sol"), ("⛅", "sol nubes"), ("☁", "nube"),
        ("🌧", "lluvia"), ("⛈", "tormenta"), ("🌩", "relampago"), ("❄", "copo de nieve"), ("☃", "muñeco de nieve"),
        ("🌬", "viento"), ("💨", "rafaga"), ("💧", "gota"), ("🌊", "ola mar"), ("🌫", "niebla"),
    ],
    "Comida": [
        ("🍏", "manzana verde"), ("🍎", "manzana roja"), ("🍐", "pera"), ("🍊", "naranja mandarina"),
        ("🍋", "limon"), ("🍌", "platano banana"), ("🍉", "sandia"), ("🍇", "uvas"), ("🍓", "fresa"),
        ("🫐", "arandanos"), ("🍈", "melon"), ("🍒", "cerezas"), ("🍑", "melocoton"), ("🥭", "mango"),
        ("🍍", "piña"), ("🥥", "coco"), ("🥝", "kiwi"), ("🍅", "tomate"), ("🍆", "berenjena"),
        ("🥑", "aguacate"), ("🥦", "brocoli"), ("🥬", "lechuga"), ("🥒", "pepino"), ("🌶", "guindilla picante"),
        ("🌽", "maiz"), ("🥕", "zanahoria"), ("🧄", "ajo"), ("🧅", "cebolla"), ("🥔", "patata"),
        ("🥐", "croissant"), ("🥖", "baguette pan"), ("🍞", "pan"), ("🥨", "pretzel"), ("🧀", "queso"),
        ("🥚", "huevo"), ("🍳", "huevo frito sarten"), ("🥓", "beicon"), ("🥩", "carne filete"),
        ("🍗", "muslo pollo"), ("🍖", "carne hueso"), ("🌭", "perrito caliente"), ("🍔", "hamburguesa"),
        ("🍟", "patatas fritas"), ("🍕", "pizza"), ("🥪", "sandwich bocadillo"), ("🌮", "taco"),
        ("🌯", "burrito"), ("🥗", "ensalada"), ("🍝", "espaguetis pasta"), ("🍜", "ramen fideos"),
        ("🍲", "olla guiso"), ("🍛", "curry"), ("🍣", "sushi"), ("🍱", "bento"), ("🥟", "empanadilla"),
        ("🍤", "gamba frita"), ("🍙", "bola arroz"), ("🍚", "arroz"), ("🍘", "galleta arroz"),
        ("🍦", "helado cucurucho"), ("🍧", "granizado"), ("🍨", "helado"), ("🍩", "donut"), ("🍪", "galleta"),
        ("🎂", "tarta cumpleaños"), ("🍰", "pastel"), ("🧁", "magdalena cupcake"), ("🍫", "chocolate"),
        ("🍬", "caramelo"), ("🍭", "piruleta"), ("🍮", "flan"), ("🍯", "miel"), ("🍿", "palomitas"),
        ("🥛", "leche"), ("☕", "cafe"), ("🍵", "te"), ("🧃", "zumo"), ("🥤", "refresco"),
        ("🍺", "cerveza"), ("🍻", "brindis cervezas"), ("🥂", "brindis copas"), ("🍷", "vino"),
        ("🍸", "coctel"), ("🍹", "bebida tropical"), ("🧉", "mate"), ("🧊", "hielo"), ("🍴", "cubiertos"),
    ],
    "Actividades": [
        ("⚽", "futbol balon"), ("🏀", "baloncesto"), ("🏈", "futbol americano"), ("⚾", "beisbol"),
        ("🎾", "tenis"), ("🏐", "voleibol"), ("🏉", "rugby"), ("🎱", "billar"), ("🏓", "ping pong"),
        ("🏸", "badminton"), ("🥅", "porteria"), ("⛳", "golf"), ("🏹", "arco flecha"), ("🎣", "pesca"),
        ("🥊", "boxeo"), ("🥋", "artes marciales"), ("⛸", "patinaje hielo"), ("🎿", "esqui"),
        ("🏂", "snowboard"), ("🏋", "pesas gimnasio"), ("🚴", "ciclismo bici"), ("🏊", "natacion"),
        ("🏄", "surf"), ("🧗", "escalada"), ("🏆", "trofeo copa ganador"), ("🥇", "medalla oro primero"),
        ("🥈", "medalla plata"), ("🥉", "medalla bronce"), ("🏅", "medalla"), ("🎖", "condecoracion"),
        ("🎫", "entrada ticket"), ("🎟", "entradas"), ("🎪", "circo"), ("🎭", "teatro"), ("🎨", "paleta arte pintura"),
        ("🎬", "claqueta cine"), ("🎤", "microfono karaoke"), ("🎧", "auriculares musica"), ("🎼", "partitura"),
        ("🎹", "piano teclado"), ("🥁", "tambor bateria"), ("🎷", "saxofon"), ("🎺", "trompeta"),
        ("🎸", "guitarra"), ("🎻", "violin"), ("🎲", "dado"), ("♟", "ajedrez"), ("🎯", "diana objetivo"),
        ("🎳", "bolos"), ("🎮", "mando videojuego"), ("🕹", "joystick"), ("🧩", "puzzle pieza"),
        ("🎉", "fiesta confeti"), ("🎊", "bola confeti"), ("🎈", "globo"), ("🎁", "regalo"), ("🎀", "lazo"),
        ("🎃", "calabaza halloween"), ("🎆", "fuegos artificiales"), ("🎇", "bengala"), ("🧨", "petardo"),
    ],
    "Viajes": [
        ("🚗", "coche"), ("🚕", "taxi"), ("🚙", "todoterreno"), ("🚌", "autobus"), ("🚎", "trolebus"),
        ("🏎", "coche de carreras"), ("🚓", "coche policia"), ("🚑", "ambulancia"), ("🚒", "bomberos"),
        ("🚐", "furgoneta"), ("🚚", "camion"), ("🚜", "tractor"), ("🛵", "scooter moto"), ("🏍", "moto"),
        ("🚲", "bicicleta"), ("🛴", "patinete"), ("🚨", "sirena alarma"), ("🚔", "policia"), ("🚍", "bus"),
        ("🚘", "coche"), ("🚖", "taxi"), ("🚡", "teleferico"), ("🚂", "locomotora tren"), ("🚆", "tren"),
        ("🚇", "metro"), ("🚊", "tranvia"), ("✈", "avion"), ("🛫", "despegue"), ("🛬", "aterrizaje"),
        ("🚀", "cohete"), ("🛸", "ovni"), ("🚁", "helicoptero"), ("⛵", "velero"), ("🚤", "lancha"),
        ("🛳", "crucero barco"), ("⚓", "ancla"), ("⛽", "gasolinera"), ("🚧", "obras"), ("🚦", "semaforo"),
        ("🗺", "mapa"), ("🗿", "moai"), ("🗽", "estatua libertad"), ("🗼", "torre"), ("🏰", "castillo"),
        ("🏯", "castillo japones"), ("🏟", "estadio"), ("🎡", "noria"), ("🎢", "montaña rusa"),
        ("⛲", "fuente"), ("⛱", "sombrilla playa"), ("🏖", "playa"), ("🏝", "isla"), ("🏜", "desierto"),
        ("🌋", "volcan"), ("⛰", "montaña"), ("🏔", "montaña nevada"), ("🏕", "acampada"), ("⛺", "tienda campaña"),
        ("🏠", "casa"), ("🏡", "casa jardin"), ("🏢", "oficina edificio"), ("🏥", "hospital"), ("🏦", "banco"),
        ("🏨", "hotel"), ("🏫", "escuela colegio"), ("🏪", "tienda"), ("🏭", "fabrica"), ("⛪", "iglesia"),
        ("🌅", "amanecer"), ("🌄", "amanecer montaña"), ("🌇", "atardecer ciudad"), ("🌃", "noche estrellas"),
        ("🌉", "puente noche"), ("🌌", "via lactea"), ("🎑", "luna"),
    ],
    "Objetos": [
        ("⌚", "reloj pulsera"), ("📱", "movil telefono"), ("💻", "portatil ordenador"), ("⌨", "teclado"),
        ("🖥", "ordenador sobremesa"), ("🖨", "impresora"), ("🖱", "raton ordenador"), ("💾", "disquete guardar"),
        ("💿", "cd"), ("📀", "dvd"), ("📷", "camara foto"), ("📸", "camara flash"), ("📹", "videocamara"),
        ("🎥", "camara cine"), ("📞", "telefono"), ("☎", "telefono fijo"), ("📺", "television"), ("📻", "radio"),
        ("🎙", "microfono estudio"), ("⏰", "despertador alarma"), ("⏱", "cronometro"), ("⌛", "reloj arena"),
        ("📡", "antena satelite"), ("🔋", "bateria"), ("🔌", "enchufe"), ("💡", "bombilla idea"),
        ("🔦", "linterna"), ("🕯", "vela"), ("🧯", "extintor"), ("💸", "dinero volando"), ("💵", "billete dolar"),
        ("💶", "billete euro"), ("💰", "bolsa dinero"), ("💳", "tarjeta credito"), ("💎", "diamante joya"),
        ("⚖", "balanza justicia"), ("🔧", "llave inglesa"), ("🔨", "martillo"), ("🛠", "herramientas"),
        ("⚙", "engranaje ajustes"), ("🔩", "tornillo"), ("🧲", "iman"), ("🔫", "pistola agua"), ("💣", "bomba"),
        ("🔪", "cuchillo"), ("🛡", "escudo"), ("🔮", "bola cristal"), ("💊", "pastilla medicina"), ("💉", "jeringa vacuna"),
        ("🧬", "adn"), ("🔬", "microscopio"), ("🔭", "telescopio"), ("🧹", "escoba"), ("🧺", "cesta"),
        ("🧻", "papel"), ("🚽", "vater"), ("🚿", "ducha"), ("🛁", "bañera"), ("🧼", "jabon"), ("🔑", "llave"),
        ("🗝", "llave antigua"), ("🚪", "puerta"), ("🛋", "sofa"), ("🛏", "cama"), ("🧸", "osito peluche"),
        ("🖼", "cuadro marco"), ("🛍", "bolsas compras"), ("🛒", "carrito compra"), ("✉", "sobre carta"),
        ("📧", "correo email"), ("📨", "correo entrante"), ("📦", "paquete caja"), ("🏷", "etiqueta"),
        ("📫", "buzon"), ("📝", "nota lapiz"), ("✏", "lapiz"), ("✒", "pluma"), ("🖊", "boligrafo"),
        ("🖌", "pincel"), ("🖍", "cera"), ("📁", "carpeta"), ("📂", "carpeta abierta"), ("📅", "calendario"),
        ("📆", "calendario"), ("📇", "fichero"), ("📈", "grafico sube"), ("📉", "grafico baja"), ("📊", "grafico barras"),
        ("📋", "portapapeles"), ("📌", "chincheta"), ("📍", "ubicacion chincheta"), ("📎", "clip"),
        ("📏", "regla"), ("📐", "escuadra"), ("✂", "tijeras"), ("🗑", "papelera"), ("🔒", "candado cerrado"),
        ("🔓", "candado abierto"), ("🔐", "candado llave"), ("📚", "libros"), ("📖", "libro abierto"),
        ("📰", "periodico"), ("🔖", "marcador"), ("🔗", "enlace link"), ("🧮", "abaco"), ("🎓", "graduacion birrete"),
        ("👓", "gafas"), ("🕶", "gafas sol"), ("👔", "corbata"), ("👕", "camiseta"), ("👖", "vaqueros"),
        ("👗", "vestido"), ("👙", "bikini"), ("👜", "bolso"), ("🎒", "mochila"), ("👟", "zapatilla"),
        ("👠", "tacon"), ("👑", "corona"), ("🎩", "sombrero copa"), ("🧢", "gorra"), ("💄", "pintalabios"),
        ("💍", "anillo"), ("☂", "paraguas"), ("🌂", "paraguas cerrado"),
    ],
    "Símbolos": [
        ("❤", "corazon rojo amor"), ("🧡", "corazon naranja"), ("💛", "corazon amarillo"), ("💚", "corazon verde"),
        ("💙", "corazon azul"), ("💜", "corazon morado"), ("🖤", "corazon negro"), ("🤍", "corazon blanco"),
        ("🤎", "corazon marron"), ("💔", "corazon roto"), ("❣", "exclamacion corazon"), ("💕", "dos corazones"),
        ("💞", "corazones girando"), ("💓", "corazon latiendo"), ("💗", "corazon creciendo"), ("💖", "corazon brillante"),
        ("💘", "corazon flecha cupido"), ("💝", "corazon lazo"), ("💟", "decoracion corazon"), ("☮", "paz"),
        ("✝", "cruz"), ("☯", "yin yang"), ("♈", "aries"), ("♉", "tauro"), ("♊", "geminis"), ("♋", "cancer"),
        ("♌", "leo"), ("♍", "virgo"), ("♎", "libra"), ("♏", "escorpio"), ("♐", "sagitario"),
        ("♑", "capricornio"), ("♒", "acuario"), ("♓", "piscis"), ("⛔", "prohibido"), ("🚫", "prohibido no"),
        ("❌", "cruz error no"), ("⭕", "circulo"), ("🛑", "stop"), ("💯", "cien puntos"), ("💢", "enfado simbolo"),
        ("♨", "aguas termales"), ("❗", "exclamacion"), ("❓", "interrogacion pregunta"), ("❕", "exclamacion blanca"),
        ("❔", "pregunta blanca"), ("‼", "doble exclamacion"), ("⁉", "exclamacion interrogacion"),
        ("⚠", "advertencia peligro"), ("🔱", "tridente"), ("⚜", "flor de lis"), ("🔰", "principiante"),
        ("♻", "reciclar"), ("✅", "check hecho correcto"), ("✔", "marca verificacion"), ("☑", "casilla marcada"),
        ("❎", "boton cruz"), ("➕", "mas sumar"), ("➖", "menos restar"), ("➗", "dividir"), ("✖", "multiplicar"),
        ("♾", "infinito"), ("💲", "dolar simbolo"), ("💱", "cambio divisa"), ("©", "copyright"), ("®", "registrado"),
        ("™", "marca comercial"), ("🔟", "diez"), ("🔢", "numeros"), ("🔤", "abc letras"), ("🆗", "ok boton"),
        ("🆕", "nuevo"), ("🆒", "cool"), ("🆓", "gratis free"), ("🆘", "sos ayuda"), ("🆙", "up"),
        ("🔴", "circulo rojo"), ("🟠", "circulo naranja"), ("🟡", "circulo amarillo"), ("🟢", "circulo verde"),
        ("🔵", "circulo azul"), ("🟣", "circulo morado"), ("⚫", "circulo negro"), ("⚪", "circulo blanco"),
        ("🟥", "cuadrado rojo"), ("🟩", "cuadrado verde"), ("🟦", "cuadrado azul"), ("⬛", "cuadrado negro"),
        ("⬜", "cuadrado blanco"), ("🔶", "rombo naranja"), ("🔷", "rombo azul"), ("🔺", "triangulo rojo"),
        ("➡", "flecha derecha"), ("⬅", "flecha izquierda"), ("⬆", "flecha arriba"), ("⬇", "flecha abajo"),
        ("↗", "flecha arriba derecha"), ("↘", "flecha abajo derecha"), ("↩", "volver"), ("🔄", "actualizar recargar"),
        ("🔁", "repetir"), ("🔀", "aleatorio"), ("▶", "reproducir play"), ("⏸", "pausa"), ("⏹", "detener"),
        ("⏺", "grabar"), ("⏭", "siguiente"), ("⏮", "anterior"), ("⏩", "avance rapido"), ("⏪", "retroceso"),
        ("🔊", "volumen alto"), ("🔇", "silencio mute"), ("🔔", "campana notificacion"), ("🔕", "campana silencio"),
        ("📣", "megafono"), ("📢", "altavoz anuncio"), ("💬", "bocadillo mensaje chat"), ("💭", "pensamiento"),
        ("🗯", "bocadillo enfado"), ("♠", "picas"), ("♣", "treboles"), ("♥", "corazones"), ("♦", "diamantes"),
        ("🃏", "comodin"), ("🀄", "mahjong"), ("🎴", "cartas flores"), ("🕐", "una en punto hora"),
        ("🏁", "bandera cuadros meta"), ("🚩", "bandera roja"), ("🏳", "bandera blanca"), ("🏴", "bandera negra"),
        ("🎌", "banderas cruzadas"), ("🆔", "identificacion"), ("📶", "señal cobertura"), ("📳", "vibracion"),
        ("📴", "movil apagado"), ("🔆", "brillo alto"), ("🔅", "brillo bajo"), ("🌐", "globo internet web"),
    ],
}


def find_font(size: int) -> ImageFont.FreeTypeFont:
    for p in FONT_CANDIDATES:
        if Path(p).exists():
            return ImageFont.truetype(p, size=size)
    raise FileNotFoundError("No colour emoji font found")


def render(em: str, px: int) -> bytes:
    """Renders one emoji into a px*px RGBA tile, centred and scaled to fit."""
    big = 128
    font = find_font(109)
    canvas = Image.new("RGBA", (big + 64, big + 64), (0, 0, 0, 0))
    ImageDraw.Draw(canvas).text((16, 16), em, font=font, embedded_color=True)
    bbox = canvas.getbbox()
    if bbox is None:
        return bytes(px * px * 4)
    glyph = canvas.crop(bbox)
    gw, gh = glyph.size
    scale = (px - max(1, px // 20)) / max(gw, gh)
    tw, th = max(1, round(gw * scale)), max(1, round(gh * scale))
    glyph = glyph.resize((tw, th), Image.LANCZOS)
    tile = Image.new("RGBA", (px, px), (0, 0, 0, 0))
    tile.alpha_composite(glyph, ((px - tw) // 2, (px - th) // 2))
    return tile.tobytes()


def rust_str(s: str) -> str:
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def main() -> None:
    seen: set[int] = set()
    rows: list[tuple[int, int, str]] = []
    blob = bytearray()
    for ci, cat in enumerate(CATEGORIES):
        for em, name in E[cat]:
            if len(em) != 1:
                raise ValueError(f"{em!r} is not a single codepoint")
            cp = ord(em)
            if cp in seen:
                continue
            seen.add(cp)
            rows.append((cp, ci, name))
            for px in SIZES:
                blob += render(em, px)
    comp = zlib.compressobj(9, zlib.DEFLATED, -15)
    OUT_BIN.write_bytes(comp.compress(bytes(blob)) + comp.flush())

    sorted_idx = sorted(range(len(rows)), key=lambda i: rows[i][0])
    out = [
        "// @generated by tools/gen_emoji.py — do not edit by hand.",
        "",
        f"pub const EMOJI_SMALL: usize = {SIZES[0]};",
        f"pub const EMOJI_LARGE: usize = {SIZES[1]};",
        "pub const CATEGORY_NAMES: [&str; %d] = [%s];" % (len(CATEGORIES), ", ".join(rust_str(c) for c in CATEGORIES)),
        "",
        "/// (codepoint, category, Spanish name and keywords), in picker order.",
        "pub static EMOJI_TABLE: [(char, u8, &str); %d] = [" % len(rows),
    ]
    for cp, ci, name in rows:
        out.append(f"    ('\\u{{{cp:X}}}', {ci}, {rust_str(name)}),")
    out.append("];")
    out.append("")
    out.append("/// Indices into `EMOJI_TABLE` sorted by codepoint (for binary search).")
    out.append("pub static EMOJI_SORTED: [u16; %d] = [" % len(rows))
    for i in range(0, len(sorted_idx), 16):
        out.append("    " + ", ".join(str(x) for x in sorted_idx[i:i + 16]) + ",")
    out.append("];")
    out.append("")
    out.append(f"pub const EMOJI_BITMAPS_LEN: usize = {len(blob)};")
    out.append("/// Raw DEFLATE stream of every tile (small then large, per emoji, RGBA).")
    out.append('pub static EMOJI_BITMAPS_DEFLATE: &[u8] = include_bytes!("emoji.deflate");')
    OUT_RS.write_text("\n".join(out) + "\n", encoding="utf-8")
    print(f"{len(rows)} emoji, {len(blob)} bytes of bitmaps")


if __name__ == "__main__":
    main()
