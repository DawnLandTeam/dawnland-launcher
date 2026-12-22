import fs from 'fs';
import path from 'path';
import zlib from 'zlib';

// Precompiled runnable mock Minecraft jar (Java 8 bytecode, valid manifest pointing to net.minecraft.client.main.Main)
export const MOCK_GAME_JAR_BASE64 =
  'UEsDBAoAAAgAAICCaV0AAAAAAAAAAAAAAAAJAAQATUVUQS1JTkYv/soAAFBLAwQUAAgICACAgmldAAAAAAAAAAAAAAAA' +
  'FAAAAE1FVEEtSU5GL01BTklGRVNULk1GFcqxCoNADADQ/eD+IWM7XNAWl9usdHR1DxohoFEucejfe10fbySVlc3TxMXk' +
  '0AwtNjEMhcl5SZ9fhleHDb7h8Z03OY2hX47T5dqfMYwkmoaNzDIoO+6iPBdaHetlrVAD/lcMMdxQSwcISoreFWUAAABs' +
  'AAAAUEsDBAoAAAgAAHCCaV0AAAAAAAAAAAAAAAAEAAAAbmV0L1BLAwQKAAAIAABwgmldAAAAAAAAAAAAAAAADgAAAG5l' +
  'dC9taW5lY3JhZnQvUEsDBAoAAAgAAHCCaV0AAAAAAAAAAAAAAAAVAAAAbmV0L21pbmVjcmFmdC9jbGllbnQvUEsDBAoA' +
  'AAgAAICCaV0AAAAAAAAAAAAAAAAaAAAAbmV0L21pbmVjcmFmdC9jbGllbnQvbWFpbi9QSwMEFAAICAgAgIJpXQAAAAAA' +
  'AAAAAAAAACQAAABuZXQvbWluZWNyYWZ0L2NsaWVudC9tYWluL01haW4uY2xhc3NtUm1PE0EQfpa+XHscguVFRMADFduK' +
  'PQVfgZioASMpQlJSP/jF7XUsi3fXy3VrwH+FH7Txgx/94E/xRxhnL2gkspeb2Zl9Zp7dmfnx6+s3APewYWMIGQtZBznk' +
  'BcYO5QfpBTLqeLutQ/K1QH5DRUo/EciUK80iCihasB0MwzkDbxz3NIWM6vY5aLKenqiut5eoSDd0QjJcL+CCwOwz6b+n' +
  'qO0GqpXI5HjNrb/eflF3V2v82RjDRQslB+OYEBg/J4uAFRsriJimXP/nBprdnfVKs4ApgZkGac222+9RwhyyH/kH+8SX' +
  'TAqY5tS7MUVP6655nJKB+kjtWgEzAkVaoZqfyN6BzY+ddTCHeYHhDum9pBtToo8Fls7j/d9lquU6WDClylDCxNcEqltS' +
  'y2DN3VzZdHsq7AdSU9vtyJDclNXl2E6HEmovmAvccLCEmwJZOlJc2Gz5ZaWZQ7p+vrVxC8sWbjuowTvTjv0DrlVbINcL' +
  'iGITt11pWrgrMB+R9kIVEbO9054fKIrYIVXk7bBg6PNumwRG64x51Q9blOzLVsCebJieT5XfnFd1gZGG5tbuyPgUb28e' +
  '+RRr1Y16Fh7/6WYa9feEUY1uP/FpS5mQorlCzeC4and4Ns0agjDTyXKFrTnWgnWu+gXihDcCqyzzqTODIk/1fQ4x0DgN' +
  'BVY/wSqNfMao0ZOn+hLr0uUBrnw39tXSItvZAa5PoDxA9STlNYkXuQnMxjLPw2lh2jSVacqwsQyHiUbwIKUWy3jImyxz' +
  'PuJ/LU2x/htQSwcIDqFxP0YCAABsAwAAUEsDBBQACAgIAICCaV0AAAAAAAAAAAAAAAAjAAAAbmV0L21pbmVjcmFmdC9j' +
  'bGllbnQvbWFpbi9NYWluLmphdmGFkMFOwzAMhu99Cq+n9hLBkDhs4gDSQEJDIG0SB8TBa73UIk0jx4UN1HcnQwN6AccQ' +
  '648//44DVi9oCTypadlTJbhVUzkmnwRkP8+y0G8cV1A5jBHukgYfGaQ46lFR0/XacQ0HolipsLdPz4BiYwnaSPcWYbGr' +
  'KCl33/QhVvuo1JquVxMSo84X+VWaiHwNjjeCsp/B8vH2ZglnJp28nP/Jrkg1WUMfSRKIva+aNaU6+Y+8D+Qvl8CeldHx' +
  'O9VmjPAWiiNmSR+kCyS6L3Kakkkri01ewuQCfO9cOfrfyI1Eft2uUdHNYDFdQOS2d6hUg8WW4KsZpAVaS0L1ZDzEuNuO' +
  'tTgdvQ0/2boRwtpERxSK85MUx7IhG7JPUEsHCFfx7/MYAQAA7wEAAFBLAQIKAAoAAAgAAICCaV0AAAAAAAAAAAAAAAAJ' +
  'AAQAAAAAAAAAAAAAAAAAAABNRVRBLUlORi/+ygAAUEsBAhQAFAAICAgAgIJpXUqK3hVlAAAAbAAAABQAAAAAAAAAAAAA' +
  'AAAAKwAAAE1FVEEtSU5GL01BTklGRVNULk1GUEsBAgoACgAACAAAcIJpXQAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAA' +
  '0gAAAG5ldC9QSwECCgAKAAAIAABwgmldAAAAAAAAAAAAAAAADgAAAAAAAAAAAAAAAAD0AAAAbmV0L21pbmVjcmFmdC9Q' +
  'SwECCgAKAAAIAABwgmldAAAAAAAAAAAAAAAAFQAAAAAAAAAAAAAAAAAgAQAAbmV0L21pbmVjcmFmdC9jbGllbnQvUEsB' +
  'AgoACgAACAAAgIJpXQAAAAAAAAAAAAAAABoAAAAAAAAAAAAAAAAAUwEAAG5ldC9taW5lY3JhZnQvY2xpZW50L21haW4v' +
  'UEsBAhQAFAAICAgAgIJpXQ6hcT9GAgAAbAMAACQAAAAAAAAAAAAAAAAAiwEAAG5ldC9taW5lY3JhZnQvY2xpZW50L21h' +
  'aW4vTWFpbi5jbGFzc1BLAQIUABQACAgIAICCaV1X8e/zGAEAAO8BAAAjAAAAAAAAAAAAAAAAACMEAABuZXQvbWluZWNy' +
  'YWZ0L2NsaWVudC9tYWluL01haW4uamF2YVBLBQYAAAAACAAIABkCAACMBQAAAAA=';

// Precompiled mock fabric mod with an unsatisfied dependency on 'missing_library_mod'
export const BROKEN_MOD_JAR_BASE64 =
  'UEsDBAoAAAgAADKDaV0AAAAAAAAAAAAAAAAJAAQATUVUQS1JTkYv/soAAFBLAwQUAAgICAAyg2ldAAAAAAAAAAAAAAAA' +
  'FAAAAE1FVEEtSU5GL01BTklGRVNULk1G803My0xLLS7RDUstKs7Mz7NSMNQz4OVyLkpNLElN0XWqtFIwMtUz0DNW0HBN' +
  'zsksKE5VcEzJLyjJLM3V5OXi5QIAUEsHCBiFWuFCAAAAQAAAAFBLAwQUAAgICAAyg2ldAAAAAAAAAAAAAAAADwAAAGZh' +
  'YnJpYy5tb2QuanNvbjXMwQqDMBAE0F+ROZYQ9Jqjd2+l1xCbRRebTclKQcR/bwh4nOHNnND3Sim8qChngRsMOMJhJ939' +
  'XPJG4lOOMPjdBIPtbV8bCYlqHJvqnnXRTY1G+pJEhTuRWJVl8R+eSyhH+3J44Lr+UEsHCNN4NVFoAAAAewAAAFBLAQIK' +
  'AAoAAAgAADKDaV0AAAAAAAAAAAAAAAAJAAQAAAAAAAAAAAAAAAAAAABNRVRBLUlORi/+ygAAUEsBAhQAFAAICAgAMoNp' +
  'XRiFWuFCAAAAQAAAABQAAAAAAAAAAAAAAAAAKwAAAE1FVEEtSU5GL01BTklGRVNULk1GUEsBAhQAFAAICAgAMoNpXdN4' +
  'NVFoAAAAewAAAA8AAAAAAAAAAAAAAAAArwAAAGZhYnJpYy5tb2QuanNvblBLBQYAAAAAAwADALoAAABUAQAAAAA=';

// CRC32 lookup table for minimal ZIP and PNG generation
const CRC32_TABLE = new Uint32Array(256);
for (let i = 0; i < 256; i++) {
  let c = i;
  for (let j = 0; j < 8; j++) {
    c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
  }
  CRC32_TABLE[i] = c >>> 0;
}

function crc32(buf: Buffer): number {
  let crc = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    crc = CRC32_TABLE[(crc ^ buf[i]) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

export interface ZipEntry {
  name: string;
  content: Buffer | string;
}

/**
 * Create a minimal, standards-compliant STORE (uncompressed) ZIP buffer with zero external dependencies.
 */
export function buildZipBuffer(entries: ZipEntry[]): Buffer {
  const localParts: Buffer[] = [];
  const centralParts: Buffer[] = [];
  let offset = 0;

  for (const entry of entries) {
    const nameBuf = Buffer.from(entry.name.replace(/\\/g, '/'), 'utf8');
    const dataBuf = Buffer.isBuffer(entry.content) ? entry.content : Buffer.from(entry.content, 'utf8');
    const crc = crc32(dataBuf);

    // Local file header (30 bytes + filename)
    const localHeader = Buffer.alloc(30);
    localHeader.writeUInt32LE(0x04034b50, 0); // signature
    localHeader.writeUInt16LE(20, 4); // version needed
    localHeader.writeUInt16LE(0x0800, 6); // UTF-8 flag
    localHeader.writeUInt16LE(0, 8); // compression method: STORE
    localHeader.writeUInt16LE(0, 10); // mod time
    localHeader.writeUInt16LE(0x5421, 12); // mod date
    localHeader.writeUInt32LE(crc, 14);
    localHeader.writeUInt32LE(dataBuf.length, 18); // compressed size
    localHeader.writeUInt32LE(dataBuf.length, 22); // uncompressed size
    localHeader.writeUInt16LE(nameBuf.length, 26);
    localHeader.writeUInt16LE(0, 28); // extra len

    localParts.push(localHeader, nameBuf, dataBuf);

    // Central directory header (46 bytes + filename)
    const centralHeader = Buffer.alloc(46);
    centralHeader.writeUInt32LE(0x02014b50, 0); // signature
    centralHeader.writeUInt16LE(20, 4); // version made by
    centralHeader.writeUInt16LE(20, 6); // version needed
    centralHeader.writeUInt16LE(0x0800, 8); // UTF-8 flag
    centralHeader.writeUInt16LE(0, 10); // compression method: STORE
    centralHeader.writeUInt16LE(0, 12); // mod time
    centralHeader.writeUInt16LE(0x5421, 14); // mod date
    centralHeader.writeUInt32LE(crc, 16);
    centralHeader.writeUInt32LE(dataBuf.length, 20);
    centralHeader.writeUInt32LE(dataBuf.length, 24);
    centralHeader.writeUInt16LE(nameBuf.length, 28);
    centralHeader.writeUInt16LE(0, 30); // extra len
    centralHeader.writeUInt16LE(0, 32); // comment len
    centralHeader.writeUInt16LE(0, 34); // disk number start
    centralHeader.writeUInt16LE(0, 36); // internal file attrs
    centralHeader.writeUInt32LE(0, 38); // external file attrs
    centralHeader.writeUInt32LE(offset, 42); // relative offset of local header

    centralParts.push(centralHeader, nameBuf);
    offset += localHeader.length + nameBuf.length + dataBuf.length;
  }

  const centralDirBuf = Buffer.concat(centralParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0); // signature
  eocd.writeUInt16LE(0, 4); // disk number
  eocd.writeUInt16LE(0, 6); // central dir disk
  eocd.writeUInt16LE(entries.length, 8); // entries on disk
  eocd.writeUInt16LE(entries.length, 10); // total entries
  eocd.writeUInt32LE(centralDirBuf.length, 12); // central dir size
  eocd.writeUInt32LE(offset, 16); // central dir offset
  eocd.writeUInt16LE(0, 20); // comment len

  return Buffer.concat([...localParts, centralDirBuf, eocd]);
}

function pngChunk(type: string, data: Buffer): Buffer {
  const typeBuf = Buffer.from(type, 'ascii');
  const lenBuf = Buffer.alloc(4);
  lenBuf.writeUInt32BE(data.length, 0);
  const crcInput = Buffer.concat([typeBuf, data]);
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(crcInput), 0);
  return Buffer.concat([lenBuf, typeBuf, data, crcBuf]);
}

/**
 * Create a valid RGBA PNG buffer (default 4x4 solid colored image).
 */
export function buildPngBuffer(width = 4, height = 4, r = 46, g = 160, b = 120, a = 255): Buffer {
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // color type RGBA
  ihdr[10] = 0; // compression
  ihdr[11] = 0; // filter
  ihdr[12] = 0; // interlace

  const rawRows: Buffer[] = [];
  for (let y = 0; y < height; y++) {
    const row = Buffer.alloc(1 + width * 4);
    row[0] = 0; // no filter
    for (let x = 0; x < width; x++) {
      const idx = 1 + x * 4;
      row[idx] = (r + x * 12) & 0xff;
      row[idx + 1] = (g + y * 12) & 0xff;
      row[idx + 2] = b & 0xff;
      row[idx + 3] = a & 0xff;
    }
    rawRows.push(row);
  }
  const idat = zlib.deflateSync(Buffer.concat(rawRows));

  return Buffer.concat([
    signature,
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', idat),
    pngChunk('IEND', Buffer.alloc(0)),
  ]);
}

export function writeMockGameJar(destinationPath: string) {
  fs.mkdirSync(path.dirname(destinationPath), { recursive: true });
  fs.writeFileSync(destinationPath, Buffer.from(MOCK_GAME_JAR_BASE64, 'base64'));
}

export function writeBrokenModJar(destinationPath: string) {
  fs.mkdirSync(path.dirname(destinationPath), { recursive: true });
  fs.writeFileSync(destinationPath, Buffer.from(BROKEN_MOD_JAR_BASE64, 'base64'));
}

export function writeMockPng(destinationPath: string, width = 16, height = 16, color?: [number, number, number]) {
  fs.mkdirSync(path.dirname(destinationPath), { recursive: true });
  const [r, g, b] = color ?? [46, 160, 120];
  fs.writeFileSync(destinationPath, buildPngBuffer(width, height, r, g, b, 255));
}

export function writeMockResourcepackZip(destinationPath: string, description = 'E2E Mock Resource Pack') {
  fs.mkdirSync(path.dirname(destinationPath), { recursive: true });
  const zip = buildZipBuffer([
    {
      name: 'pack.mcmeta',
      content: JSON.stringify({ pack: { pack_format: 15, description } }),
    },
    {
      name: 'assets/minecraft/texts/splashes.txt',
      content: 'E2E Splash!\n',
    },
  ]);
  fs.writeFileSync(destinationPath, zip);
}

export function writeMockShaderpackZip(destinationPath: string, name = 'E2E Shader') {
  fs.mkdirSync(path.dirname(destinationPath), { recursive: true });
  const zip = buildZipBuffer([
    {
      name: 'shaders/gbuffers_basic.vsh',
      content: `// ${name}\nvoid main() { gl_Position = ftransform(); }\n`,
    },
    {
      name: 'shaders/shaders.properties',
      content: 'profile.DEFAULT=SHADOWS\n',
    },
  ]);
  fs.writeFileSync(destinationPath, zip);
}

export function writeMockDatapackZip(destinationPath: string, description = 'E2E Mock Datapack') {
  fs.mkdirSync(path.dirname(destinationPath), { recursive: true });
  const zip = buildZipBuffer([
    {
      name: 'pack.mcmeta',
      content: JSON.stringify({ pack: { pack_format: 48, description } }),
    },
    {
      name: 'data/e2e/function/test.mcfunction',
      content: 'say E2E datapack loaded\n',
    },
  ]);
  fs.writeFileSync(destinationPath, zip);
}

export function writeMockWorldDir(worldDir: string, worldName?: string) {
  fs.mkdirSync(path.join(worldDir, 'datapacks'), { recursive: true });
  fs.mkdirSync(path.join(worldDir, 'region'), { recursive: true });
  const name = worldName ?? path.basename(worldDir);
  // Minimal gzip-compressed placeholder level.dat (valid gzip header)
  const gzipped = zlib.gzipSync(Buffer.from(`E2E_WORLD:${name}`, 'utf8'));
  fs.writeFileSync(path.join(worldDir, 'level.dat'), gzipped);
  fs.writeFileSync(path.join(worldDir, 'icon.png'), buildPngBuffer(8, 8, 90, 140, 210, 255));
}

export function buildMockMrpackBuffer(packName = 'E2E Local Modpack', versionId = '1.0.0', mcVersion = '1.20.1'): Buffer {
  return buildZipBuffer([
    {
      name: 'modrinth.index.json',
      content: JSON.stringify({
        formatVersion: 1,
        game: 'minecraft',
        versionId,
        name: packName,
        summary: 'E2E deterministic local modpack',
        files: [],
        dependencies: {
          minecraft: mcVersion,
        },
      }),
    },
    {
      name: 'overrides/config/e2e.txt',
      content: `pack=${packName}\n`,
    },
  ]);
}

export function writeMockMrpackZip(destinationPath: string, packName = 'E2E Local Modpack', versionId = '1.0.0', mcVersion = '1.20.1') {
  fs.mkdirSync(path.dirname(destinationPath), { recursive: true });
  fs.writeFileSync(destinationPath, buildMockMrpackBuffer(packName, versionId, mcVersion));
}

export function writeMockFabricModJar(
  destinationPath: string,
  modId: string,
  modName: string,
  version = '1.0.0',
  description = 'E2E mock fabric mod',
) {
  fs.mkdirSync(path.dirname(destinationPath), { recursive: true });
  const zip = buildZipBuffer([
    {
      name: 'META-INF/MANIFEST.MF',
      content: 'Manifest-Version: 1.0\r\nCreated-By: Dawnland-E2E\r\n\r\n',
    },
    {
      name: 'fabric.mod.json',
      content: JSON.stringify({
        schemaVersion: 1,
        id: modId,
        version,
        name: modName,
        description,
        environment: '*',
        depends: {
          fabricloader: '>=0.14.0',
        },
      }),
    },
  ]);
  fs.writeFileSync(destinationPath, zip);
}
