import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { verify as dcapVerify } from '@phala/dcap-qvl';
import { describe, expect, it, vi } from 'vitest';

import { hex } from '../crypto/internal.js';
import { transportKeyBinding } from './sealed.js';
import {
  DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER,
  createQuoteVerifier,
  trustedMeasurementsFromReleases,
  type DcapCollateral,
  type DcapVerifiedReport,
  type DcapVerify,
  type PublishedMrtds,
} from './verify.js';

// A real TDX quote and the Intel-signed collateral for it, from dcap-qvl's own
// samples, as core's calimero-tee-attestation tests them: the collateral is in
// the JSON form a node returns with `includeCollateral`.
const fixture = (name: string) => fileURLToPath(new URL(`./fixtures/${name}`, import.meta.url));
const QUOTE = new Uint8Array(readFileSync(fixture('tdx_quote.bin')));
const COLLATERAL = JSON.parse(readFileSync(fixture('tdx_quote_collateral.json'), 'utf8')) as DcapCollateral;
// A moment inside that collateral's validity window (2025-06-27).
const AT = 1_751_000_000_000;
const QUOTE_B64 = Buffer.from(QUOTE).toString('base64');

// The sample quote's own report data and MRTD, read once from the verified
// report, so the tests below say what they check rather than repeat hex.
const sample = dcapVerify(QUOTE, COLLATERAL, AT / 1000);
const sampleTd = sample.report.data as {
  mrTd: Uint8Array;
  reportData: Uint8Array;
  rtMr0: Uint8Array;
  rtMr1: Uint8Array;
  rtMr2: Uint8Array;
  rtMr3: Uint8Array;
};
const MRTD = hex(sampleTd.mrTd);
// The sample's image: every register, as a release's published-mrtds.json lists it.
const IMAGE = {
  mrtd: MRTD,
  rtmr0: hex(sampleTd.rtMr0),
  rtmr1: hex(sampleTd.rtMr1),
  rtmr2: hex(sampleTd.rtMr2),
  rtmr3: hex(sampleTd.rtMr3),
};
const NONCE = hex(sampleTd.reportData.slice(0, 32));
const SUFFIX = hex(sampleTd.reportData.slice(32));

// The collateral as it reads naming Intel TCB evaluation data `number`. Only Intel
// can re-sign it, so its signatures no longer verify for any other number.
const withEvaluationData = (number: number): DcapCollateral => ({
  ...COLLATERAL,
  tcb_info: COLLATERAL.tcb_info.replace(/"tcbEvaluationDataNumber":\d+/, `"tcbEvaluationDataNumber":${number}`),
});
// The sample collateral is Intel's evaluation data 17 (June 2025), below the floor
// every verifier enforces (DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER, 20). To test the
// other checks on the real quote, `genuine` verifies its signatures against the
// genuine collateral while the floor reads CURRENT, the same collateral naming 20.
const CURRENT = withEvaluationData(DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER);
const genuine: DcapVerify = (quote, collateral, nowSecs) =>
  dcapVerify(quote, collateral === CURRENT ? COLLATERAL : collateral, nowSecs);

const real = (overrides: Partial<Parameters<typeof createQuoteVerifier>[0]> = {}) =>
  createQuoteVerifier({ dcapVerify: genuine, allowedMeasurements: [IMAGE], now: () => AT, ...overrides });

describe('createQuoteVerifier on a real quote', () => {
  it('accepts a genuine quote from a trusted image that commits to the binding', async () => {
    const verifier = real();
    await expect(
      verifier({ quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: SUFFIX, collateral: CURRENT }),
    ).resolves.toBe(true);
    expect(verifier.includeCollateral).toBe(true);
  });

  it('refuses a quote that commits to another binding', async () => {
    await expect(
      real()({ quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: '00'.repeat(32), collateral: CURRENT }),
    ).rejects.toThrow('does not commit to this nonce and binding');
  });

  it('refuses an image it does not trust', async () => {
    await expect(
      real({ allowedMeasurements: [{ ...IMAGE, rtmr3: 'ab'.repeat(48) }] })({
        quoteB64: QUOTE_B64,
        nonce: NONCE,
        reportDataSuffix: SUFFIX,
        collateral: CURRENT,
      }),
    ).rejects.toThrow('are not an image this verifier trusts');
  });

  it('never combines the registers of different images', async () => {
    const args = { quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: SUFFIX, collateral: CURRENT };
    const other = 'ab'.repeat(48);
    // Each of the sample's registers is trusted, but each by a different image.
    const split = real({
      allowedMeasurements: [
        { ...IMAGE, rtmr1: other },
        { ...IMAGE, rtmr2: other },
        { ...IMAGE, rtmr3: other },
      ],
    });
    await expect(split(args)).rejects.toThrow('are not an image this verifier trusts');
    await expect(real({ allowedMeasurements: [{ ...IMAGE, rtmr1: other }, IMAGE] })(args)).resolves.toBe(true);
  });

  it('accepts MRTD allowlists only together with the image registers', async () => {
    const args = { quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: SUFFIX, collateral: CURRENT };
    const lists = {
      allowedMeasurements: undefined,
      allowedMrtd: [MRTD],
      allowedRtmr1: [IMAGE.rtmr1],
      allowedRtmr2: [IMAGE.rtmr2],
      allowedRtmr3: [IMAGE.rtmr3],
    };
    await expect(real(lists)(args)).resolves.toBe(true);
    await expect(real({ ...lists, allowedMrtd: ['ab'.repeat(48)] })(args)).rejects.toThrow('MRTD');
  });

  it('checks an RTMR only when asked to', async () => {
    const args = { quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: SUFFIX, collateral: CURRENT };
    await expect(real({ allowedRtmr0: [hex(sampleTd.rtMr0)] })(args)).resolves.toBe(true);
    await expect(real({ allowedRtmr0: ['cd'.repeat(48)] })(args)).rejects.toThrow('RTMR0');
  });

  it('refuses a tampered quote', async () => {
    const tampered = QUOTE.slice();
    tampered[200] ^= 0x01; // a byte of the signed TD report body
    await expect(
      real()({
        quoteB64: Buffer.from(tampered).toString('base64'),
        nonce: NONCE,
        reportDataSuffix: SUFFIX,
        collateral: CURRENT,
      }),
    ).rejects.toThrow('did not verify');
  });

  it('refuses collateral outside its validity window', async () => {
    await expect(
      real({ now: () => Date.UTC(2040, 0, 1) })({
        quoteB64: QUOTE_B64,
        nonce: NONCE,
        reportDataSuffix: SUFFIX,
        collateral: CURRENT,
      }),
    ).rejects.toThrow('did not verify');
  });

  it('gets collateral itself when the node sends none, and refuses without a way to', async () => {
    const fetchCollateral = vi.fn(async () => CURRENT);
    const args = { quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: SUFFIX };
    await expect(real({ fetchCollateral })(args)).resolves.toBe(true);
    expect(fetchCollateral).toHaveBeenCalledWith(QUOTE);
    await expect(real()(args)).rejects.toThrow('no collateral');
  });
});

describe('the TCB evaluation data floor (core DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER)', () => {
  const args = (collateral: DcapCollateral) => ({ quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: SUFFIX, collateral });
  // dcap-qvl's verdict on the sample quote, whatever the collateral says, so
  // the floor is the one thing that differs between the cases below.
  const upToDate: DcapVerify = () => ({ status: 'UpToDate', report: { type: 'td10', data: sampleTd } });
  const verifier = (overrides: Partial<Parameters<typeof createQuoteVerifier>[0]> = {}) =>
    createQuoteVerifier({ dcapVerify: upToDate, allowedMeasurements: [IMAGE], ...overrides });

  it('is the same number as core', () => {
    expect(DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER).toBe(20);
  });

  // A collateral source serving an older, still Intel-signed baseline makes an
  // out-of-date platform read UpToDate: core's nodes refuse such a verdict.
  it('refuses a verdict from the 2025 sample collateral, Intel-signed evaluation data 17', async () => {
    expect(JSON.parse(COLLATERAL.tcb_info).tcbEvaluationDataNumber).toBe(17);
    await expect(
      createQuoteVerifier({ dcapVerify, allowedMeasurements: [IMAGE], now: () => AT })(args(COLLATERAL)),
    ).rejects.toThrow('Intel TCB evaluation data 17, older than the minimum 20');
  });

  it('accepts evaluation data at or above the floor', async () => {
    await expect(verifier()(args(withEvaluationData(20)))).resolves.toBe(true);
    await expect(verifier()(args(withEvaluationData(22)))).resolves.toBe(true);
    await expect(verifier()(args(withEvaluationData(19)))).rejects.toThrow('evaluation data 19, older than the minimum 20');
  });

  it('refuses collateral whose evaluation data is unknown', async () => {
    for (const tcb_info of ['{}', '{"tcbEvaluationDataNumber":"20"}', '{"tcbEvaluationDataNumber":-1}', 'not json']) {
      await expect(verifier()(args({ ...COLLATERAL, tcb_info }))).rejects.toThrow(
        'evaluation data the platform\'s TCB status was computed against is unknown (minimum 20)',
      );
    }
  });

  it('can be raised by a policy, never lowered', async () => {
    await expect(verifier({ minTcbEvaluationDataNumber: 22 })(args(withEvaluationData(21)))).rejects.toThrow(
      'evaluation data 21, older than the minimum 22',
    );
    await expect(verifier({ minTcbEvaluationDataNumber: 22 })(args(withEvaluationData(22)))).resolves.toBe(true);
    await expect(verifier({ minTcbEvaluationDataNumber: 0 })(args(withEvaluationData(17)))).rejects.toThrow(
      'evaluation data 17, older than the minimum 20',
    );
    expect(() => verifier({ minTcbEvaluationDataNumber: Number.NaN })).toThrow('minTcbEvaluationDataNumber');
    expect(() => verifier({ minTcbEvaluationDataNumber: 20.5 })).toThrow('minTcbEvaluationDataNumber');
  });
});

describe('createQuoteVerifier policy', () => {
  const report = (status: string, type = 'td10'): DcapVerifiedReport => ({
    status,
    report: { type, data: sampleTd },
  });
  const args = { quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: SUFFIX, collateral: CURRENT };

  it('accepts up-to-date and out-of-date platforms by default, and nothing else', async () => {
    const verifier = (status: string, allowedTcbStatuses?: string[]) =>
      createQuoteVerifier({ dcapVerify: () => report(status), allowedMeasurements: [IMAGE], allowedTcbStatuses });
    await expect(verifier('UpToDate')(args)).resolves.toBe(true);
    await expect(verifier('OutOfDate')(args)).resolves.toBe(true);
    await expect(verifier('SWHardeningNeeded')(args)).rejects.toThrow('SWHardeningNeeded');
    await expect(verifier('Revoked')(args)).rejects.toThrow('Revoked');
    await expect(verifier('OutOfDate', ['UpToDate'])(args)).rejects.toThrow('TCB status is OutOfDate');
  });

  it('refuses a revoked platform even when told to accept it', async () => {
    const verifier = createQuoteVerifier({
      dcapVerify: () => report('Revoked'),
      allowedMeasurements: [IMAGE],
      allowedTcbStatuses: ['Revoked'],
    });
    await expect(verifier(args)).rejects.toThrow('Revoked');
  });

  // Whatever dcapVerify was given: a debug TD's memory and registers are open
  // to the host, so its measurements prove nothing about what runs in it.
  it('refuses a debug TD, or one whose attributes it cannot read, whatever dcapVerify allows', async () => {
    const withAttributes = (tdAttributes: Uint8Array | undefined, type = 'td10'): DcapVerifiedReport => {
      const td = { ...sampleTd, tdAttributes };
      return { status: 'UpToDate', report: { type, data: type === 'td15' ? { base: td } : td } };
    };
    const verifierFor = (r: DcapVerifiedReport) => createQuoteVerifier({ dcapVerify: () => r, allowedMeasurements: [IMAGE] });

    const debug = new Uint8Array(8);
    debug[0] = 0x01;
    await expect(verifierFor(withAttributes(debug))(args)).rejects.toThrow('debug TD');
    await expect(verifierFor(withAttributes(debug, 'td15'))(args)).rejects.toThrow('debug TD');
    await expect(verifierFor(withAttributes(undefined))(args)).rejects.toThrow('debug TD');
    await expect(verifierFor(withAttributes(new Uint8Array(4)))(args)).rejects.toThrow('debug TD');
    await expect(verifierFor(withAttributes(new Uint8Array(8)))(args)).resolves.toBe(true);
  });

  it('refuses a quote that is not TDX', async () => {
    const verifier = createQuoteVerifier({ dcapVerify: () => report('UpToDate', 'sgx'), allowedMeasurements: [IMAGE] });
    await expect(verifier(args)).rejects.toThrow('not a TDX one');
  });

  it('passes the time now, in seconds', async () => {
    const dcap = vi.fn(() => report('UpToDate'));
    await createQuoteVerifier({ dcapVerify: dcap, allowedMeasurements: [IMAGE], now: () => 1_234_567_890 })(args);
    expect(dcap).toHaveBeenCalledWith(QUOTE, CURRENT, 1_234_567);
  });

  it('will not be built to accept nothing, or with a measurement that is not one', () => {
    expect(() => createQuoteVerifier({ dcapVerify })).toThrow('No image is trusted');
    expect(() => createQuoteVerifier({ dcapVerify, allowedMeasurements: [] })).toThrow(
      'allowedMeasurements is empty',
    );
    expect(() => createQuoteVerifier({ dcapVerify, allowedMeasurements: [{ ...IMAGE, rtmr2: 'aabb' }] })).toThrow(
      'allowedMeasurements[0].rtmr2',
    );
    expect(() =>
      createQuoteVerifier({ dcapVerify, allowedMeasurements: [IMAGE], allowedRtmr2: ['zz'] }),
    ).toThrow('allowedRtmr2');
  });

  it('will not trust an MRTD alone, which names the firmware and not the image', () => {
    expect(() => createQuoteVerifier({ dcapVerify, allowedMrtd: [MRTD] })).toThrow('does not name an image');
    expect(() =>
      createQuoteVerifier({ dcapVerify, allowedMrtd: [MRTD], allowedRtmr1: [IMAGE.rtmr1], allowedRtmr2: [IMAGE.rtmr2] }),
    ).toThrow('does not name an image');
  });
});

describe('trustedMeasurementsFromReleases', () => {
  // The shape of a mero-tee release's published-mrtds.json, cut to what is read.
  const release = (tag: string, rtmr3: string, statuses = ['uptodate', 'outofdate']): PublishedMrtds => ({
    role: 'node',
    tag,
    profiles: {
      'locked-read-only': { ...IMAGE, rtmr3, allowed_tcb_statuses: statuses },
      debug: { ...IMAGE, rtmr3: 'dd'.repeat(48), allowed_tcb_statuses: statuses },
    },
  });

  it('accepts a release that allows uptodate alone or with outofdate', () => {
    const only = trustedMeasurementsFromReleases([release('2.3.78', IMAGE.rtmr3, ['uptodate'])], {
      profile: 'locked-read-only',
    });
    expect(only.allowedTcbStatuses).toEqual(['UpToDate']);
    const both = trustedMeasurementsFromReleases([release('2.3.78', IMAGE.rtmr3, ['uptodate', 'outofdate'])], {
      profile: 'locked-read-only',
    });
    expect(both.allowedTcbStatuses).toEqual(['UpToDate', 'OutOfDate']);
  });

  it('takes uptodate and outofdate from a release that lists none', () => {
    const bare = release('2.3.78', IMAGE.rtmr3);
    for (const image of Object.values(bare.profiles)) delete image.allowed_tcb_statuses;
    const options = trustedMeasurementsFromReleases([bare], { profile: 'locked-read-only' });
    expect(options.allowedTcbStatuses).toEqual(['UpToDate', 'OutOfDate']);
  });

  it('refuses a release that allows another status, or no uptodate', () => {
    for (const statuses of [['uptodate', 'outofdate', 'revoked'], ['uptodate', 'swhardeningneeded'], ['outofdate']]) {
      expect(() =>
        trustedMeasurementsFromReleases([release('2.3.78', IMAGE.rtmr3, statuses)], { profile: 'locked-read-only' }),
      ).toThrow('only ["uptodate"]');
    }
  });

  it("trusts each release's image of one profile, by all of its measurements", () => {
    const options = trustedMeasurementsFromReleases([release('2.3.76', 'aa'.repeat(48)), release('2.3.78', IMAGE.rtmr3)], {
      profile: 'locked-read-only',
    });
    expect(options.allowedMeasurements).toEqual([{ ...IMAGE, rtmr3: 'aa'.repeat(48) }, IMAGE]);
    expect(options.allowedTcbStatuses).toEqual(['UpToDate', 'OutOfDate']);
  });

  describe('firmware pairs', () => {
    const A = { mrtd: 'a1'.repeat(48), rtmr0: 'b1'.repeat(48) };
    const B = { mrtd: 'a2'.repeat(48), rtmr0: 'b2'.repeat(48) };
    const withPairs = (allowed_firmware: unknown): PublishedMrtds => {
      const base = release('2.3.78', IMAGE.rtmr3);
      base.profiles['locked-read-only'] = { ...base.profiles['locked-read-only'], allowed_firmware } as never;
      return base;
    };
    const trust = (allowed_firmware: unknown) =>
      trustedMeasurementsFromReleases([withPairs(allowed_firmware)], { profile: 'locked-read-only' });
    const { mrtd: _m, rtmr0: _r, ...rest } = IMAGE;

    it('trusts each pair with the image RTMR1-3 and ignores the legacy mrtd and rtmr0', () => {
      expect(trust([A, B]).allowedMeasurements).toEqual([
        { ...A, ...rest },
        { ...B, ...rest },
      ]);
    });

    it('reads a profile that publishes pairs without a single mrtd and rtmr0', () => {
      const published = withPairs([A, B]);
      const profile = published.profiles['locked-read-only'] as { mrtd?: string; rtmr0?: string };
      delete profile.mrtd;
      delete profile.rtmr0;
      const options = trustedMeasurementsFromReleases([published], { profile: 'locked-read-only' });
      expect(options.allowedMeasurements).toEqual([
        { ...A, ...rest },
        { ...B, ...rest },
      ]);
    });

    it('lower-cases upper-case pair values', () => {
      const upper = { mrtd: A.mrtd.toUpperCase(), rtmr0: A.rtmr0.toUpperCase() };
      expect(trust([upper]).allowedMeasurements).toEqual([{ ...A, ...rest }]);
    });

    it('keeps the legacy single measurement when no pairs are published', () => {
      const options = trustedMeasurementsFromReleases([release('2.3.78', IMAGE.rtmr3)], { profile: 'locked-read-only' });
      expect(options.allowedMeasurements).toEqual([IMAGE]);
    });

    it('admits either listed firmware and refuses a mixed pair', async () => {
      const args = { quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: SUFFIX, collateral: CURRENT };
      const quoteFirmware = { mrtd: IMAGE.mrtd, rtmr0: IMAGE.rtmr0 };
      const other = { mrtd: 'cc'.repeat(48), rtmr0: 'dd'.repeat(48) };
      const admits = (pairs: unknown) =>
        createQuoteVerifier({ dcapVerify: genuine, now: () => AT, ...trust(pairs) })(args);
      await expect(admits([other, quoteFirmware])).resolves.toBe(true);
      await expect(admits([quoteFirmware, other])).resolves.toBe(true);
      await expect(admits([other])).rejects.toThrow('are not an image this verifier trusts');
      const mixed = [
        { mrtd: quoteFirmware.mrtd, rtmr0: other.rtmr0 },
        { mrtd: other.mrtd, rtmr0: quoteFirmware.rtmr0 },
      ];
      await expect(admits(mixed)).rejects.toThrow('are not an image this verifier trusts');
    });

    it('refuses a pair list that is present but malformed, never falling back', () => {
      const bad = [
        null,
        [],
        'nope',
        Array.from({ length: 33 }, () => A),
        [{ mrtd: A.mrtd }],
        [{ mrtd: A.mrtd, rtmr0: A.rtmr0, extra: 'x' }],
        [{ mrtd: A.mrtd, rtmr0: 'abcd' }],
        [{ mrtd: 'zz'.repeat(48), rtmr0: A.rtmr0 }],
        [{ mrtd: `0x${A.mrtd.slice(2)}`, rtmr0: A.rtmr0 }],
        [{ mrtd: ` ${A.mrtd} `, rtmr0: A.rtmr0 }],
        [{ mrtd: A.mrtd, rtmr0: 7 }],
        [null],
      ];
      for (const pairs of bad) {
        expect(() => trust(pairs), JSON.stringify(pairs)).toThrow('allowed_firmware');
      }
    });

    it('admits 32 pairs', () => {
      expect(trust(Array.from({ length: 32 }, () => A)).allowedMeasurements).toHaveLength(32);
    });
  });

  it('builds a verifier that accepts the release image and not another profile of it', async () => {
    const args = { quoteB64: QUOTE_B64, nonce: NONCE, reportDataSuffix: SUFFIX, collateral: CURRENT };
    const locked = trustedMeasurementsFromReleases([release('2.3.78', IMAGE.rtmr3)], { profile: 'locked-read-only' });
    await expect(createQuoteVerifier({ dcapVerify: genuine, now: () => AT, ...locked })(args)).resolves.toBe(true);
    const debug = trustedMeasurementsFromReleases([release('2.3.78', IMAGE.rtmr3)], {
      profile: 'debug',
      allowDebugProfile: true,
    });
    await expect(createQuoteVerifier({ dcapVerify: genuine, now: () => AT, ...debug })(args)).rejects.toThrow(
      'are not an image this verifier trusts',
    );
  });

  // A debug profile's image runs with SSH and the operator's tooling inside the
  // TD, so its measurements name an image the operator can read; only
  // locked-read-only is a production image.
  it('trusts only the production profile unless debug profiles are asked for', () => {
    const debugRelease = {
      ...release('2.3.78', IMAGE.rtmr3),
      profiles: {
        ...release('2.3.78', IMAGE.rtmr3).profiles,
        'debug-read-only': { ...IMAGE, rtmr3: 'ee'.repeat(48), allowed_tcb_statuses: ['uptodate'] },
      },
    };
    for (const profile of ['debug', 'debug-read-only']) {
      expect(() => trustedMeasurementsFromReleases([debugRelease], { profile })).toThrow(
        `${JSON.stringify(profile)} is not a production profile`,
      );
      expect(() =>
        trustedMeasurementsFromReleases([debugRelease], { profile, allowDebugProfile: false }),
      ).toThrow('not a production profile');
      expect(
        trustedMeasurementsFromReleases([debugRelease], { profile, allowDebugProfile: true }).allowedMeasurements,
      ).toHaveLength(1);
    }
    expect(
      trustedMeasurementsFromReleases([debugRelease], { profile: 'locked-read-only' }).allowedMeasurements,
    ).toEqual([IMAGE]);
  });

  it('accepts only the TCB statuses every release accepts', () => {
    const options = trustedMeasurementsFromReleases(
      [release('2.3.76', IMAGE.rtmr3, ['uptodate']), release('2.3.78', IMAGE.rtmr3)],
      { profile: 'locked-read-only' },
    );
    expect(options.allowedTcbStatuses).toEqual(['UpToDate']);
  });

  it('refuses what it cannot read as a node release', () => {
    expect(() => trustedMeasurementsFromReleases([], { profile: 'locked-read-only' })).toThrow('No release');
    expect(() => trustedMeasurementsFromReleases([release('2.3.78', IMAGE.rtmr3)], { profile: 'prod' })).toThrow(
      'has no profile "prod"',
    );
    expect(() =>
      trustedMeasurementsFromReleases([{ ...release('2.3.78', IMAGE.rtmr3), role: 'kms' }], {
        profile: 'locked-read-only',
      }),
    ).toThrow('not of a node image');
    expect(() =>
      trustedMeasurementsFromReleases([release('2.3.78', IMAGE.rtmr3, ['sometimes'])], { profile: 'locked-read-only' }),
    ).toThrow('only ["uptodate"]');
    expect(() =>
      trustedMeasurementsFromReleases([release('2.3.78', IMAGE.rtmr3, ['outofdate'])], {
        profile: 'locked-read-only',
      }),
    ).toThrow('only ["uptodate"]');
  });
});
