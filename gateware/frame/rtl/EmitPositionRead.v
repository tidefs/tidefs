(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.String Strings.Ascii Lists.List NArith.NArith Numbers.DecimalString.
Require Import PositionRead.
Import ListNotations.
Local Open Scope string_scope.
Definition dec n := NilZero.string_of_uint (N.to_uint n).
Definition bin op (x y:string) := "(" ++ x ++ " " ++ op ++ " " ++ y ++ ")".
Definition enable := guard (bin "&&") (bin "||") (fun s=>"!" ++ s) (bin "==")
  "64'd0" "2'd1" "2'd2" "reset" "arm" "close_req" "release_req" "reg_read" "reg_write"
  "lifecycle" "session_id" "control_session".
Definition source_pin b := match b with Command=>"command_consumer" | Receipt=>"receipt_consumer"
 | Produced=>"completion_producer" | Credited=>"completion_consumer" | Decided=>"decided_position" end.
Definition select_word w := "      12'd" ++ dec (addr w) ++ ": {reg_read_ok,reg_read_data} = {1'b1," ++
  source_pin (fst w) ++ (match snd w with Low=>"[31:0]" | High=>"[63:32]" end) ++ "};".
Definition lines := String.concat (String (ascii_of_nat 10) EmptyString).
Definition rtl := lines
 (["module tidefs_position_read(";
   "  input wire reset, arm, close_req, release_req, reg_read, reg_write,";
   "  input wire [1:0] lifecycle, input wire [63:0] session_id, control_session,";
   "  input wire [11:0] command_reg_address,";
   "  input wire [63:0] command_consumer, receipt_consumer, completion_producer, completion_consumer, decided_position,";
   "  output reg reg_read_ok, output reg [31:0] reg_read_data);";
   ("  wire enabled = " ++ enable ++ ";")%string;
   "  always @* begin"; "    {reg_read_ok,reg_read_data} = 33'd0;";
   "    if (enabled) case (command_reg_address)"] ++ map select_word words ++
  ["      default: ;"; "    endcase"; "  end"; "endmodule";""])%list.
Definition variant b := match b with Command=>"Consumer" | Receipt=>"ReceiptConsumer"
 | Produced=>"CompletionProducer" | Credited=>"CompletionConsumer" | Decided=>"Admission" end.
Definition rust_arm b := "    Position::" ++ variant b ++ " => (" ++ dec (offset b Low) ++ ", " ++
  dec (offset b High) ++ "),".
Definition rust := lines (["match position {"] ++ map rust_arm banks ++ ["}";""])%list.
Set Printing Width 100000.
Redirect "position_rtl" Eval vm_compute in rtl.
Redirect "position_rust" Eval vm_compute in rust.
