// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Command boundary for the synchronous file transport. The trusted registration
// is selected by queue position, NOT by any address or identity in proposed.
module tidefs_join_dispatch(
  input wire slot_idle, command_valid, registration_valid,
  input wire [1023:0] proposed, registered,
  input wire [127:0] dataset, input wire [31:0] payload_len,
  input wire [1725:0] sideband,
  output wire accepted, rejected, output wire [1725:0] sample);
  wire [63:0] address=proposed[255:192];
  wire [15:0] kind=proposed[303:288];
  wire [127:0] tag=proposed[191:64];
  wire [63:0] ticket=proposed[895:832], binding=proposed[959:896];
  // Sixteen aligned 4096-byte pages starting at 0x100_0000_0000.
  wire shape=proposed[63:0]==64'h0000000000020001 && proposed[1023:960]==0 &&
             address[63:16]==48'h000001000000 && address[11:0]==0 &&
             proposed[287:256]==4096 && proposed[319:304]==1 && (kind==1 || kind==2) &&
             tag[127:64]!=0 && tag[63:0]!=0 && ticket!=0 && binding!=0 && payload_len<=4032;
  wire inspect=slot_idle && !sideband[259] && command_valid && registration_valid;
  wire matches_head=shape && proposed==registered;
  assign accepted=inspect && matches_head;
  assign rejected=inspect && !matches_head;
  // The descriptor carries neither dataset nor logical length. Both come from
  // the head registration, never from the bytes about to be verified.
  wire [944:0] identity={binding,ticket,1'b1,tag,proposed[831:576],dataset,
                         proposed[575:320],payload_len,kind};
  // Preserve control and the staging reader's beat, but only the accepted
  // descriptor can start a command and provide its captured identity.
  assign sample={sideband[1725:1212],accepted ? identity : sideband[1211:267],
                 sideband[266:259],accepted,sideband[257:0]};
endmodule

// Single-slot file transport participant. sample is the actual VerifyIO bus
// on this edge so the host can check a transfer against its own registration.
module tidefs_join_slot(input wire clk, command_valid, registration_valid,
  input wire [1023:0] proposed, registered, input wire [127:0] dataset,
  input wire [31:0] payload_len, input wire [1725:0] sideband,
  input wire read_ready, response_valid, input wire [127:0] response_tag,
  input wire [63:0] response_address, input wire [5:0] response_bytes,
  input wire [255:0] response_data, output wire [192:0] read_offer,
  input wire completion_ready, output wire [512:0] completion_offer,
  output wire accepted, rejected, output wire [1725:0] sample, output wire [454:0] offer);
  wire [1725:0] stream;
  tidefs_stage_reader reader(.beat_ready(offer[388]), .held(offer[387]), .*);
  wire completion_take;
  tidefs_join_completion completion(.reset_slot(sideband[259]), .*);
  // Raw auxiliary TAKE cannot bypass the completion consumer.
  wire [1725:0] reply={stream[1725:257],completion_take,stream[255:0]};
  tidefs_join_dispatch dispatch(.slot_idle(offer[389]), .sideband(reply), .*);
  tidefs_frame_verify verifier(.clk(clk), .sample(sample), .offer(offer));
endmodule
