import Foundation
import XCTest

@testable import MeroKit

/// An agent allowlist's `(mrtd, rtmr0)` firmware pairs, on the real sample quote.
final class AgentFirmwarePairTests: XCTestCase {
    private let real = FirmwarePair(mrtd: TeeFixture.mrtd.uppercased(), rtmr0: TeeFixture.rtmr0)
    private let other = FirmwarePair(
        mrtd: String(repeating: "c", count: 96), rtmr0: String(repeating: "d", count: 96))

    /// Legacy lists that match nothing, so only the pairs can admit the quote.
    private func paired(_ pairs: [FirmwarePair]) -> AgentPolicy {
        AgentPolicy(
            allowedTcbStatuses: ["uptodate"], allowedMrtd: [String(repeating: "e", count: 96)], allowedRtmr0: [],
            allowedRtmr1: [TeeFixture.rtmr1], allowedRtmr2: [TeeFixture.rtmr2], allowedRtmr3: [TeeFixture.rtmr3],
            allowedFirmware: pairs)
    }

    private func verifier(_ policy: AgentPolicy) throws -> QuoteVerifier {
        let collateral = try TeeFixture.current
        return try agentQuoteVerifier(
            policy, fetchCollateral: { _ in collateral }, dcapVerify: TeeFixture.genuine, now: { TeeFixture.at })
    }

    func testAdmitsEitherListedPair() async throws {
        for pairs in [[other, real], [real, other]] {
            let admits = try verifier(paired(pairs))
            let accepted = try await admits.verify(try TeeFixture.args())
            XCTAssertTrue(accepted)
        }
    }

    func testRefusesAMixedPair() async throws {
        let mixed = try verifier(
            paired([
                FirmwarePair(mrtd: real.mrtd, rtmr0: other.rtmr0), FirmwarePair(mrtd: other.mrtd, rtmr0: real.rtmr0),
            ]))
        let args = try TeeFixture.args()
        assertTeeRefusal(await teeAsyncThrownMessage { _ = try await mixed.verify(args) }, "not an image")
    }

    func testRefusesAnEmptyOrMalformedListNeverFallingBack() throws {
        for pairs in [[], [FirmwarePair(mrtd: real.mrtd, rtmr0: "ab")]] {
            assertTeeRefusal(teeThrownMessage { _ = try self.verifier(self.paired(pairs)) }, "allowed_firmware")
        }
    }

    /// A pairs-only file decodes; a present list that is not pair objects does not.
    func testDecodesPairsAndRefusesNullOrNonObjectPairs() throws {
        func decode(_ firmware: String) throws -> AgentPolicy {
            let json = """
                {"allowed_tcb_statuses":["uptodate"],"allowed_rtmr1":[],"allowed_rtmr2":[],"allowed_rtmr3":[],\
                "allowed_firmware":\(firmware)}
                """
            return try MeroJSON.decode(AgentPolicy.self, from: Data(json.utf8))
        }
        let read = try decode(#"[{"mrtd":"\#(real.mrtd)","rtmr0":"\#(real.rtmr0)"}]"#)
        XCTAssertEqual(read.allowedFirmware, [real])
        for bad in ["null", #""nope""#, #"[["\#(real.mrtd)","\#(real.rtmr0)"]]"#, #"[{"mrtd":"\#(real.mrtd)"}]"#] {
            XCTAssertNotNil(teeThrownMessage { _ = try decode(bad) }, bad)
        }
    }
}
