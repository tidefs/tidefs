(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.String Strings.Ascii Lists.List.
Require Import AbortWords.
Import ListNotations.
Local Open Scope string_scope.

Definition signal p := match p with
  | Clear=>"clear" | AtLow=>"low_write" | AtHigh=>"high_write" | AtTrigger=>"trigger_write"
  | Full=>"whole" | LowSet=>"(phase == LOW)" | Ready=>"(phase == ARMED)"
  | Nonzero=>"({data,lo} != 64'd0)" | One=>"(data == 32'd1)" end.
Definition label a := match a with Keep=>"KEEP" | Forget=>"FORGET" | Stage=>"STAGE"
                                 | Load=>"LOAD" | Fire=>"FIRE" end.
Fixpoint mux t := match t with Act a=>label a | If p y n=>
  "(" ++ signal p ++ " ? " ++ mux y ++ " : " ++ mux n ++ ")" end.
Definition assign (lhs rhs:string) := if String.eqb lhs rhs then "" else lhs ++ " <= " ++ rhs ++ "; ".
Definition writes a := assignments
  (fun p l h=>assign "phase" p ++ assign "lo" l ++ assign "hi" h)
  "phase" "EMPTY" "LOW" "ARMED" "lo" "hi" "data" a.
Definition arm a := "      " ++ label a ++ ": begin " ++ writes a ++ "end".
Definition actions := [Keep;Forget;Stage;Load;Fire].
Definition matches f := String.concat " || "
  (map (fun a=>"(action == " ++ label a ++ ")") (filter f actions)).
Definition source := String.concat (String (ascii_of_nat 10) EmptyString)
  (["module tidefs_abort_registers(";
    "  input wire clk, clear, write_enabled, input wire [11:0] address,";
    "  input wire [3:0] strobe, input wire [31:0] data,";
    "  output wire write_ok, trigger, output wire [63:0] operation);";
    "  localparam [1:0] EMPTY=0, LOW=1, ARMED=2;";
    "  reg [1:0] phase; reg [31:0] lo, hi;";
    "  wire low_write = write_enabled && address == 12'h100;";
    "  wire high_write = write_enabled && address == 12'h104;";
    "  wire trigger_write = write_enabled && address == 12'h108;";
    "  wire whole = strobe == 4'b1111;";
    "  localparam [2:0] KEEP=0, FORGET=1, STAGE=2, LOAD=3, FIRE=4;";
    ("  wire [2:0] action = " ++ mux rule ++ ";")%string;
    ("  assign write_ok = " ++ matches acknowledged ++ ";")%string;
    ("  assign trigger = " ++ matches triggers ++ ";")%string;
    "  // The dispatcher samples operation only when trigger is asserted.";
    "  assign operation = {hi,lo};";
    "  always @(posedge clk) begin"; "    case (action)"] ++ map arm actions ++
   ["    endcase"; "  end"; "endmodule";""])%list.
Set Printing Width 100000.
Redirect "abort_words_rtl" Eval vm_compute in source.
