// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// One VerifyIO slot. Command, data, receipt and abort share one sampled edge.
// A trusted producer supplies the receipt only after its local storage fence.
module tidefs_frame_verify(input wire clk, input wire [1725:0] sample, output wire [454:0] offer, output wire receipt_take);
  wire reset_slot=sample[259], start=sample[258], valid=sample[257], take=sample[256];
  wire [127:0] incoming_tag=sample[1082:955];
  wire incoming_join=sample[1083];
  wire [63:0] incoming_ticket=sample[1147:1084], incoming_binding=sample[1211:1148];
  reg [944:0] captured;
  wire [127:0] tag=captured[815:688];
  wire join_mode=captured[816];
  wire [63:0] ticket=captured[880:817], binding=captured[944:881];
  wire [255:0] expected=captured[687:432];
  reg [7:0] beats;
  reg bad_header, bad_padding, bad_size, refused, aborted, receipt_seen;
  wire [258:0] hash_offer;
  wire stopped=bad_size || refused || aborted;
  wire idle=!stopped && hash_offer[258], ready=!stopped && hash_offer[257];
  wire hashed=!stopped && hash_offer[256];
  wire header_error, padding_error;
  wire [2:0] verdict;
  tidefs_frame_check checks(.beat(sample[255:0]), .beat_index(beats[6:0]),
    .kind_id(captured[15:0]), .payload_len(captured[47:16]), .object_id(captured[175:48]),
    .version_id(captured[239:176]), .ordinal_id(captured[303:240]), .dataset_id(captured[431:304]),
    .seen_header(bad_header), .seen_padding(bad_padding), .received({19'd0,beats,5'd0}),
    .expected_hash(expected), .actual_hash(hash_offer[255:0]), .hash_done(hashed),
    .header_error(header_error), .padding_error(padding_error), .verdict(verdict));
  wire stable_local=hashed && verdict==0 && join_mode && receipt_seen;
  wire held=stopped || stable_local || (hashed && (!join_mode || verdict!=0));
  wire [2:0] code=aborted ? 7 : refused ? 6 : bad_size ? 1 : held ? verdict : 6;
  wire [255:0] result=held && (hashed || aborted) ? hash_offer[255:0] : 256'd0;
  assign offer={held && join_mode ? ticket : 64'd0, stable_local, idle, ready, held,
                held ? tag : 128'd0, code, result};

  wire admit=idle && start, accept=ready && valid;
  wire refuse=admit && (((incoming_ticket==0)==incoming_join) ||
    (incoming_join && (incoming_binding==0 || incoming_tag[63:0]==0 || incoming_tag[127:64]==0)));
  wire wrong=beats[7] || sample[266:261]!=32 || (sample[260]!=(beats==127));
  wire pending=!idle && !held;
  wire abort_now=pending && sample[1725] && incoming_tag==tag;
  wire discard=reset_slot || (held && take);
  wire stop=abort_now || refuse || (accept && wrong);
  wire [511:0] receipt={expected,binding,ticket,tag};
  assign receipt_take=!reset_slot && pending && !stop && join_mode && !receipt_seen &&
                      sample[1212] && sample[1724:1213]==receipt;
  // Abort before hash completion invalidates the engine. After completion,
  // leave the engine holding its digest until discard; no second 256-bit
  // register is needed. The stopped slot cannot accept another start/beat.
  wire reset_hash=discard || (stop && !hashed);
  tidefs_frame_hash engine(.clk(clk), .command({reset_hash,admit,accept,1'b0,sample[255:0]}), .offer(hash_offer));

  always @(posedge clk) begin
    if (discard) begin
      bad_size<=0; refused<=0; aborted<=0; receipt_seen<=0;
    end else if (!held) begin
      if (admit) begin
        captured<=sample[1211:267]; beats<=0; bad_header<=0; bad_padding<=0; receipt_seen<=0;
      end else if (receipt_take)
        receipt_seen<=1;
      if (abort_now) aborted<=1;
      else if (refuse) refused<=1;
      else if (accept && wrong) bad_size<=1;
      else if (accept) begin beats<=beats+1'b1; bad_header<=header_error; bad_padding<=padding_error; end
    end
  end
endmodule
