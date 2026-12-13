// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// The function owns drain, including its DMA quarantine and service
// leases. The link supplies the last accepted generation, even offline.
module attachment_step(input clk, cold_reset, online, drained, quiet, load, retire,
    input [63:0] session, minimum_generation, generation, attachment,
    input [47:0] mac_local, mac_peer, input [31:0] timeout, input [255:0] key,
    output invariant, transition);
    wire bound, install, remove;
    wire [63:0] current;
    wire [255:0] active_key;
    tidefs_attachment dut(.*);
    wire safe = !cold_reset && quiet && drained && !online;
    wire valid = session>current && minimum_generation>=generation &&
        |minimum_generation && |attachment && |key && mac_local!=mac_peer && timeout>=512;
    wire take = safe && !bound && load && !retire && valid;
    wire drop = safe && bound && retire && !load;
    assign invariant = install==take && remove==drop && bound==(|active_key) && (!bound || |current);
    reg next_bound;
    reg [63:0] next_session;
    reg [255:0] next_key;
    always @(posedge clk) begin
        next_bound <= !cold_reset && (take || (bound && !drop));
        next_session <= cold_reset ? 0 : take ? session : current;
        next_key <= cold_reset || drop ? 0 : take ? key : active_key;
    end
    assign transition = bound==next_bound && active_key==next_key && current==next_session;
endmodule
