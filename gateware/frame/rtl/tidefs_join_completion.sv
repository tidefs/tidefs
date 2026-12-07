// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// The verifier already holds its entire result while stalled. Format that
// held offer directly so transferring the record and taking the slot are
// the same edge. Low bits are the first bytes of the little-endian v1 ABI.
module tidefs_join_completion(input wire [454:0] offer,
  input wire reset_slot, completion_ready, output wire completion_take,
  output wire [512:0] completion_offer);
  wire [2:0] code=offer[258:256];
  wire stable_local=offer[390];
  // Code zero is a Join success only with the stable bit. Do not turn a
  // Verify-only success, or an inconsistent stable/error pair, into a Join.
  wire valid=offer[387] && !reset_slot && (stable_local == (code==0));
  wire [31:0] status=(code==0) ? 32'd2 : (code==7) ? 32'd5 :
                      (code>=3 && code<=5) ? 32'd4 : 32'd3;
  assign completion_offer=valid ? {1'b1,offer[255:0],32'd0,status,
                                   offer[454:391],offer[386:259]} : 513'd0;
  assign completion_take=valid && completion_ready;
endmodule
