// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Wishbone Classic: a waiting selection and a present request are both
// necessary. An absent request has no effect, even at the response edge.
module management_step(
    input clk, cold_reset, mgmt_cyc, mgmt_stb, mgmt_we,
    input [6:0] mgmt_adr, input [3:0] mgmt_sel, input [2:0] mgmt_cti,
    input [1:0] mgmt_bte, input [31:0] mgmt_dat_w,
    input [63:0] net_generation, file_generation, input [7:0] status,
    input net_installed, file_installed, net_removed, file_removed,
    input valid_map, output invariant, transition);
    wire mgmt_ack, mgmt_err, waiting, locked, net_load, file_load, net_retire, file_retire;
    wire [31:0] mgmt_dat_r;
    wire net_read_only, net_single_block;
    wire [6:0] cursor;
    wire [287:0] tag_words, mount_tag;
    wire [959:0] resources;
    wire [447:0] grant;
    tidefs_management dut(.*);
    wire request = !cold_reset && mgmt_cyc && mgmt_stb;
    wire fire = waiting && request;
    wire whole = fire && mgmt_sel==15 && !mgmt_cti && !mgmt_bte;
    wire write = whole && mgmt_we;
    wire [6:0] a = mgmt_adr;
    wire boot = write && !locked && a==cursor && a<30;
    wire naming = write && !locked && a==cursor && a>=64 && a<=72;
    function automatic tag_ok(input [287:0] name);
        integer j;
        reg ended;
        begin
            ended = 0;
            tag_ok = name[7:0]!=0;
            for(j=0;j<36;j=j+1) begin
                if (!name[8*j+:8]) ended = 1;
                else if (ended || name[8*j+:8]<33 || name[8*j+:8]>126) tag_ok = 0;
            end
        end
    endfunction
    wire [63:0] sectors = resources[95:32];
    wire [63:0] proposed = grant[447:384];
    // The byte length is a multiple of 4096 and fits in a signed offset.
    function automatic size_ok(input [63:0] count);
        size_ok = count!=0 && count[2:0]==0 && count<64'h0040000000000000;
    endfunction
    wire seal = write && !locked && a==30 && cursor==73 && mgmt_dat_w==1 &&
        valid_map && size_ok(sectors) && tag_ok(tag_words);
    wire cancel = write && a==31 && !mgmt_dat_w;
    wire stage = write && locked && ((a>=32 && a<=45) || (a>=48 && a<=59)) &&
        (cursor==0 ? a==32 || a==48 : a==cursor);
    wire command = write && locked && mgmt_dat_w==1;
    wire growth = proposed>sectors && net_generation!=0 && grant[127:64]>net_generation;
    wire nl = write && locked && cursor==46 && a==46 && (mgmt_dat_w>=1 && mgmt_dat_w<=3) &&
        size_ok(proposed) && (proposed==sectors || growth);
    wire fl = command && cursor==60 && a==60;
    wire nr = command && !cursor && a==47;
    wire fr = command && !cursor && a==61;
    wire read = whole && !mgmt_we && (a==31 || a==46 || a==47 || a==62 || a==63);
    wire ok = read || boot || naming || seal || cancel || stage || (nl && net_installed) ||
        (fl && file_installed) || (nr && net_removed) || (fr && file_removed);
    wire [31:0] result = !read ? 0 : a==31 ? {23'b0,status,locked} :
        a==46 ? net_generation[31:0] : a==47 ? net_generation[63:32] :
        a==62 ? file_generation[31:0] : file_generation[63:32];
    assign invariant = mgmt_ack==ok && mgmt_err==(fire && !ok) && mgmt_dat_r==result &&
        {net_load,file_load,net_retire,file_retire}=={nl,fl,nr,fr} &&
        (locked ? !cursor || (cursor>=33 && cursor<=46) || (cursor>=49 && cursor<=60) :
                  cursor<30 || (cursor>=64 && cursor<=73)) &&
        mount_tag==(locked ? tag_words : 0) && (!locked || tag_ok(tag_words)) &&
        (!locked || size_ok(sectors)) && ((locked && cursor!=0) || !grant);
    reg next_locked, next_waiting, next_read_only, next_single_block;
    reg [6:0] next_cursor;
    reg [287:0] next_tag;
    reg [959:0] next_resources;
    reg [447:0] next_grant;
    integer i;
    always @(posedge clk) begin
        // Only a successful block install may enable writes. A failed
        // install, guest reset, or file handoff cannot change the mode.
        next_read_only <= cold_reset || (nr && net_removed) ? 1 :
            (nl && net_installed) ? mgmt_dat_w==2 : net_read_only;
        next_single_block <= cold_reset || (nr && net_removed) ? 0 :
            (nl && net_installed) ? mgmt_dat_w==3 : net_single_block;
        next_locked <= !cold_reset && (locked || seal);
        next_waiting <= request && !waiting;
        next_cursor <= cold_reset ? 0 : boot && a==29 ? 64 :
            boot || naming || stage ? a+1 : fire && !read ? 0 : cursor;
        for (i=0;i<9;i=i+1)
            next_tag[i*32+:32] <= cold_reset ? 0 : naming && a==64+i ? mgmt_dat_w : tag_words[i*32+:32];
        for (i=0;i<30;i=i+1)
            next_resources[i*32+:32] <= cold_reset ? 0 : boot && a==i ? mgmt_dat_w : resources[i*32+:32];
        // The entire resource map is immutable after lock except for an
        // atomic capacity update on a successful block install.
        if (nl && net_installed) next_resources[95:32] <= proposed;
        for (i=0;i<14;i=i+1)
            next_grant[i*32+:32] <= cold_reset || (fire && !stage && !read) ? 0 :
                stage && (a==32+i || a==48+i) ? mgmt_dat_w : grant[i*32+:32];
    end
    assign transition = locked==next_locked && waiting==next_waiting && cursor==next_cursor &&
        resources==next_resources && tag_words==next_tag &&
        grant==next_grant && net_read_only==next_read_only && net_single_block==next_single_block;
endmodule
