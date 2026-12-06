(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.String Strings.Ascii Lists.List.
Require Import ReadCredits.
Import ListNotations.
Local Open Scope string_scope.
Definition name p := match p with
  | Reset=>"reset" | Want=>"want" | Ready=>"read_ready" | Response=>"response_valid"
  | Valid0=>"valid0" | Valid1=>"valid1"
  | Eq0=>"(returned == token0)" | Eq1=>"(returned == token1)" end.
Fixpoint emit (e : expr) := match e with
  | Inp p=>name p | NotE a=>"!" ++ emit a
  | AndE a b=>"(" ++ emit a ++ " && " ++ emit b ++ ")"
  | OrE a b=>"(" ++ emit a ++ " || " ++ emit b ++ ")" end.
Definition emit_cell n r :=
  ["  always @(posedge clk) begin";
   "    valid" ++ n ++ " <= " ++ emit (next_valid r) ++ ";";
   "    if (" ++ emit (capture r) ++ ") token" ++ n ++ " <= issued_token;";
   "  end"].
Definition source := String.concat (String (ascii_of_nat 10) EmptyString)
  (["module tidefs_read_credits(";
    "  input wire clk, reset, want, read_ready, response_valid,";
    "  input wire [191:0] issued_token, returned,";
    "  output wire request, reads_drained);";
    "  reg valid0, valid1;"; "  reg [191:0] token0, token1;";
    ("  assign request = " ++ emit request ++ ";")%string;
    ("  assign reads_drained = " ++ emit drained ++ ";")%string] ++
   emit_cell "0" first ++ emit_cell "1" second ++ ["endmodule";""])%list.
Set Printing Width 100000.
Redirect "read_credits_rtl" Eval vm_compute in source.
