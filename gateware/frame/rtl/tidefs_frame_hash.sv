// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// One full, unkeyed 4096-byte frame. All transfers sample the pre-edge
// Exchange offer; assert synchronous reset before the first transaction.
module tidefs_frame_hash(
  input wire clk,
  input wire [259:0] command,
  output wire [258:0] offer);
  localparam [2:0] IDLE=0, LOW=1, HIGH=2, MIX=3, HELD=4;
  localparam [1:0] LEAF=0, PARENT=1, ROOT=2;
  localparam [255:0] IV=256'h5be0cd191f83d9ab9b05688c510e527fa54ff53a3c6ef372bb67ae856a09e667;

  reg [2:0] phase, round_no;
  reg [1:0] chunk, node;
  reg [3:0] block_no;
  reg [255:0] low_beat, cv, earlier_leaf, left_tree;
  reg [511:0] message, mix_state;
  wire [511:0] mixed, permuted;
  tidefs_hash_round round_unit(.state_in(mix_state), .message_in(message),
                               .state_out(mixed), .next_message(permuted));
  wire [255:0] folded = mixed[511:256] ^ mixed[255:0];
  wire first_block = block_no == 0, last_block = block_no == 15;
  assign offer = {(phase == IDLE), (phase == LOW || phase == HIGH),
                  (phase == HELD), (phase == HELD ? cv : 256'd0)};

  function automatic [511:0] seed(input [255:0] chaining_value, input [31:0] counter, flags);
    seed = {flags, 32'd64, 32'd0, counter, IV[127:0], chaining_value};
  endfunction
  // Adjacent chunks use the saved leaf; the final parent uses the saved tree.
  wire start_root = node == PARENT && chunk == 3;
  wire merge_children = start_root || (node == LEAF && last_block && chunk[0]);

  always @(posedge clk) begin
    if (command[259]) phase <= IDLE;
    else case (phase)
      IDLE: if (command[258]) begin chunk <= 0; block_no <= 0; phase <= LOW; end
      LOW: if (command[257]) begin low_beat <= command[255:0]; phase <= HIGH; end
      HIGH: if (command[257]) begin
        message <= {command[255:0],low_beat};
        mix_state <= seed(first_block ? IV : cv, {30'd0,chunk}, {30'd0,last_block,first_block});
        round_no <= 0; node <= LEAF; phase <= MIX;
      end
      MIX: if (round_no != 6) begin
        mix_state <= mixed; message <= permuted; round_no <= round_no + 1'b1;
      end else if (node == ROOT) begin
        cv <= folded; phase <= HELD;
      end else if (merge_children) begin
        message <= {folded, (start_root ? left_tree : earlier_leaf)};
        mix_state <= seed(IV, 0, start_root ? 12 : 4);
        node <= start_root ? ROOT : PARENT;
        round_no <= 0;
        if (!start_root) block_no <= 0;
      end else if (node == PARENT) begin
        left_tree <= folded; chunk <= 2; phase <= LOW;
      end else if (!last_block) begin
        cv <= folded; block_no <= block_no + 1'b1; phase <= LOW;
      end else begin
        block_no <= 0;
        earlier_leaf <= folded; chunk <= chunk + 1'b1; phase <= LOW;
      end
      HELD: if (command[256]) phase <= IDLE;
      default: phase <= IDLE;
    endcase
  end
endmodule
