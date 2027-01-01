// A job that really uses the GPU, for trying out the queue.
//
//     gpu-task [--gb 3] [--seconds 30]
//
// It fills so much memory of the GPU with numbers, and then works through all
// of it again and again. The work comes in short pieces with a pause after
// each, so that the screen stays smooth. In the end every number is compared
// with what the processor has worked out for itself.
//
// Asked to stop, it finishes the piece that it is at, compares, gives the
// memory back and ends in the ordinary way.
//
// Each line that it prints is JSON. Exit codes: 0 everything is right, 1 a
// number is wrong, 2 the command line makes no sense, 3 the GPU cannot do it.

import CoreGraphics
import Darwin
import Foundation
import Metal

let mostGB = 6.0
let mostSeconds = 120.0
/// One piece of memory. The GPU gets one at a time.
let chunkBytes = 64 << 20
let perChunk = chunkBytes / 4
/// The numbers repeat after so many, or the processor would need minutes.
let perRow = 256
/// So long the GPU may be busy without a pause, in seconds. The next frame of
/// the screen has to wait for that. The pause is three times as long, so that two
/// of these at once still leave half of the GPU to everybody else.
let pieceSeconds = 0.006
let pauseSeconds = 0.018

let source = """
#include <metal_stdlib>
using namespace metal;

struct Part { uint seed; uint steps; };

kernel void fill(device uint *data [[buffer(0)]], constant Part &part [[buffer(1)]],
                 uint at [[thread_position_in_grid]]) {
    data[at] = part.seed + at % \(perRow) + 1;
}

kernel void work(device uint *data [[buffer(0)]], constant Part &part [[buffer(1)]],
                 uint at [[thread_position_in_grid]]) {
    uint x = data[at];
    for (uint step = 0; step < part.steps; step++) {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
    }
    data[at] = x;
}

kernel void total(device const uint *data [[buffer(0)]], device uint *sums [[buffer(1)]],
                  uint row [[thread_position_in_grid]]) {
    uint sum = 0;
    for (uint at = 0; at < \(perRow); at++) {
        sum += data[row * \(perRow) + at] * (2 * at + 1);
    }
    sums[row] = sum;
}
"""

struct Part {
    var seed: UInt32
    var steps: UInt32
}

var askedToStop: sig_atomic_t = 0

func say(_ line: [String: Any]) {
    var line = line
    line["at"] = (Date().timeIntervalSince1970 * 1000).rounded() / 1000
    let data = try! JSONSerialization.data(withJSONObject: line, options: [.sortedKeys, .withoutEscapingSlashes])
    FileHandle.standardOutput.write(data + Data("\n".utf8))
}

func fail(_ code: Int32, _ why: String) -> Never {
    say(["what": "failed", "why": why])
    exit(code)
}

/// What macOS counts as the memory of this process, in MB.
func footprintMB() -> Double {
    var info = rusage_info_v4()
    let done = withUnsafeMutablePointer(to: &info) {
        $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) { proc_pid_rusage(getpid(), RUSAGE_INFO_V4, $0) }
    }
    return done == 0 ? (Double(info.ri_phys_footprint) / 1_048_576).rounded() : -1
}

func number(after name: String, or usual: Double, atMost most: Double) -> Double {
    let arguments = CommandLine.arguments
    guard let at = arguments.firstIndex(of: name) else { return usual }
    guard at + 1 < arguments.count, let value = Double(arguments[at + 1]), value > 0, value <= most else {
        fail(2, "\(name) needs a number above 0 and up to \(Int(most))")
    }
    return value
}

/// What the sum of each row has to be, worked out without the GPU.
func expected(seed: UInt32, steps: Int) -> UInt32 {
    var row = (0..<UInt32(perRow)).map { seed + $0 + 1 }
    row.withUnsafeMutableBufferPointer { row in
        // All of them one step on, so that several go at once.
        for _ in 0..<steps {
            for at in 0..<perRow {
                var x = row[at]
                x ^= x &<< 13
                x ^= x &>> 17
                x ^= x &<< 5
                row[at] = x
            }
        }
    }
    return row.indices.reduce(0) { $0 &+ row[$1] &* UInt32(2 * $1 + 1) }
}

/// Everything that needs the GPU. When this is gone, the memory is as well.
final class Work {
    let device: MTLDevice
    let queue: MTLCommandQueue
    var kernels: [String: MTLComputePipelineState] = [:]
    var chunks: [MTLBuffer] = []
    /// How often each chunk was worked through.
    var steps: [Int] = []
    var busy = 0.0
    var longest = 0.0

    init() {
        guard let device = MTLCreateSystemDefaultDevice() ?? MTLCopyAllDevices().first,
            let queue = device.makeCommandQueue()
        else { fail(3, "there is no GPU that this program can use") }
        (self.device, self.queue) = (device, queue)
        do {
            let library = try device.makeLibrary(source: source, options: nil)
            for name in ["fill", "work", "total"] {
                kernels[name] = try device.makeComputePipelineState(function: library.makeFunction(name: name)!)
            }
        } catch {
            fail(3, "the GPU does not take the program: \(error)")
        }
    }

    /// One piece of work and the pause after it. Returns how long the GPU was busy.
    @discardableResult
    func run(_ name: String, _ chunk: MTLBuffer, _ count: Int, part: Part? = nil, into sums: MTLBuffer? = nil) -> Double {
        guard let commands = queue.makeCommandBuffer(), let encoder = commands.makeComputeCommandEncoder() else {
            fail(3, "the GPU takes no more commands")
        }
        let kernel = kernels[name]!
        encoder.setComputePipelineState(kernel)
        encoder.setBuffer(chunk, offset: 0, index: 0)
        if var part { encoder.setBytes(&part, length: MemoryLayout<Part>.stride, index: 1) }
        if let sums { encoder.setBuffer(sums, offset: 0, index: 1) }
        encoder.dispatchThreads(
            MTLSize(width: count, height: 1, depth: 1),
            threadsPerThreadgroup: MTLSize(width: kernel.threadExecutionWidth, height: 1, depth: 1))
        encoder.endEncoding()
        commands.commit()
        commands.waitUntilCompleted()
        if commands.status != .completed {
            fail(3, "the GPU has given up: \(commands.error.map { "\($0)" } ?? "no reason given")")
        }
        let took = commands.gpuEndTime - commands.gpuStartTime
        busy += took
        longest = max(longest, took)
        usleep(UInt32(max(pauseSeconds, 3 * took) * 1_000_000))
        return took
    }

    /// Private memory belongs to the GPU alone. It is only taken once it is written to.
    func fill(bytes: Int) {
        for number in 0..<max(1, bytes / chunkBytes) where askedToStop == 0 {
            guard let chunk = device.makeBuffer(length: chunkBytes, options: .storageModePrivate) else {
                fail(3, "no more memory after \(number * chunkBytes >> 20) MB")
            }
            chunks.append(chunk)
            steps.append(0)
            run("fill", chunk, perChunk, part: Part(seed: seed(number), steps: 0))
        }
    }

    func seed(_ number: Int) -> UInt32 { UInt32(number * perRow) }

    func work(until end: Date) {
        // Begin with little, and find out how much fits into one piece.
        var each = 8
        var number = 0
        var told = Date.distantPast
        while askedToStop == 0, Date() < end {
            let took = autoreleasepool { run("work", chunks[number], perChunk, part: Part(seed: 0, steps: UInt32(each))) }
            steps[number] += each
            let better = Double(each) * pieceSeconds / max(took, 0.0001)
            each = min(max(1, Int(min(better, Double(each) * 1.5))), 2048)
            number = (number + 1) % chunks.count
            if Date().timeIntervalSince(told) >= 1 {
                told = Date()
                say(["what": "working", "footprint_mb": footprintMB(), "gpu_mb": device.currentAllocatedSize >> 20,
                     "steps_each": each])
            }
        }
    }

    /// How many rows are not what they should be.
    func wrongRows() -> Int {
        let rows = perChunk / perRow
        guard let sums = device.makeBuffer(length: rows * 4, options: .storageModeShared) else {
            fail(3, "no memory for the sums")
        }
        var wrong = 0
        for (number, chunk) in chunks.enumerated() {
            autoreleasepool { _ = run("total", chunk, rows, into: sums) }
            let right = expected(seed: seed(number), steps: steps[number])
            let found = UnsafeBufferPointer(start: sums.contents().assumingMemoryBound(to: UInt32.self), count: rows)
            wrong += found.lazy.filter { $0 != right }.count
        }
        return wrong
    }
}

let gb = number(after: "--gb", or: 3, atMost: mostGB)
let seconds = number(after: "--seconds", or: 30, atMost: mostSeconds)
if let odd = CommandLine.arguments.dropFirst().enumerated().first(where: {
    $0.offset % 2 == 0 && !["--gb", "--seconds"].contains($0.element)
}) {
    fail(2, "what is \(odd.element)? usage: gpu-task [--gb 3] [--seconds 30]")
}
signal(SIGTERM) { _ in askedToStop = 1 }
signal(SIGINT) { _ in askedToStop = 1 }

let begun = Date()
var wrong = 0
autoreleasepool {
    let work = Work()
    let room = Double(work.device.recommendedMaxWorkingSetSize) / 1_073_741_824
    if gb > room { fail(3, "the GPU may use \(room) GB at most") }
    say(["what": "begin", "gpu": work.device.name, "gb": gb, "seconds": seconds, "footprint_mb": footprintMB()])
    work.fill(bytes: Int(gb * 1_073_741_824))
    say(["what": "filled", "footprint_mb": footprintMB(), "gpu_mb": work.device.currentAllocatedSize >> 20,
         "after_s": Date().timeIntervalSince(begun)])
    work.work(until: begun.addingTimeInterval(seconds))
    wrong = work.wrongRows()
    let took = Date().timeIntervalSince(begun)
    say(["what": "result", "right": wrong == 0, "wrong_rows": wrong, "rows": work.chunks.count * perChunk / perRow,
         "steps": work.steps.reduce(0, +), "stopped_early": askedToStop != 0, "ran_s": took,
         "gpu_busy_share": work.busy / took, "longest_piece_ms": work.longest * 1000])
}
// The GPU may need a moment to let go of it. This is looked at for a second.
for _ in 0..<20 where footprintMB() > 200 { usleep(50_000) }
say(["what": "end", "footprint_mb": footprintMB()])
exit(wrong == 0 ? 0 : 1)
