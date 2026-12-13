// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Each edge is checked from every legal initial control state. The endpoint
// accepts a held offer once and returns a single later ordered retirement.
module dma_step(input clk, cold_reset, stop, request, write,
    input [63:0] base, limit, address, input [4:0] size, input [127:0] data,
    input dma_ready, ack_valid, ack_failed, output invariant, transition);
    wire dma_valid, dma_write, waiting, idle, failed, retired, accepted;
    wire [63:0] dma_address;
    wire [4:0] dma_size;
    wire [127:0] dma_data;
    tidefs_queue_dma dut(.*);
    wire bounds = size > 0 && size <= 16 && base <= address && address < limit && size <= limit-address;
    wire debt = dma_valid || waiting;
    wire retire = waiting && ack_valid;
    assign invariant = !(waiting && dma_valid) && idle == !debt &&
        accepted == (!cold_reset && !stop && !debt && request && bounds && !ack_valid) &&
        retired == (!cold_reset && !stop && retire && !ack_failed) &&
        failed == (!cold_reset && !stop && ((ack_valid && (!waiting || ack_failed)) ||
                    (!debt && request && !bounds)));
    reg next_valid, next_waiting, reset_edge;
    reg [197:0] command;
    always @(posedge clk) begin
        reset_edge <= cold_reset;
        next_valid <= accepted || (dma_valid && !dma_ready);
        next_waiting <= (waiting && !ack_valid) || (dma_valid && dma_ready);
        command <= accepted ? {write,address,size,data} : {dma_write,dma_address,dma_size,dma_data};
    end
    assign transition = reset_edge ? idle : (dma_valid == next_valid && waiting == next_waiting &&
        (!dma_valid || {dma_write,dma_address,dma_size,dma_data} == command));
endmodule

// Refine Completion.v's successful prefix, with repeated payload stores and
// no status byte on a filesystem queue. 'advance' is a successful retirement,
// never a request, a fault or a timeout. 'clear' abandons the prefix.
module publish_step(input clk, clear, start, block, advance, input [17:0] length, capacity,
    input [4:0] amount, output invariant, transition);
    wire payload, status, element, release_index, published, idle;
    wire [17:0] remaining;
    wire needs_status;
    wire [31:0] written;
    tidefs_queue_commit dut(.*);
    wire [4:0] phase={release_index,element,status,payload,idle};
    wire valid_amount=amount>0 && amount<=16 && amount<=remaining;
    assign invariant = (phase==1 || phase==2 || phase==4 || phase==8 || phase==16) &&
        payload==(remaining!=0) && (!status || needs_status) &&
        published==(release_index && advance && !clear);
    reg [4:0] expected;
    reg [17:0] left;
    reg require_byte;
    reg [31:0] prefix;
    always @(posedge clk) begin
        expected <= phase;
        left <= remaining;
        require_byte <= needs_status;
        prefix <= written;
        if (clear) begin expected<=1; left<=0; require_byte<=0; prefix<=0; end
        else if (idle && start) begin
            expected <= length!=0 ? 2 : (block ? 4 : 8);
            left <= length; require_byte <= block;
            // Count status only when it immediately follows initialized data.
            // A failed read leaves a gap before its final status store.
            prefix <= block && length==capacity ? {14'b0,length}+1 : length;
        end else if (advance && payload && valid_amount) begin
            left <= remaining-amount;
            if (remaining==amount) expected <= needs_status ? 4 : 8;
        end else if (advance && (status || element || release_index))
            expected <= release_index ? 1 : (phase<<1);
    end
    assign transition = phase==expected && remaining==left && require_byte==needs_status &&
                        written==prefix;
endmodule
