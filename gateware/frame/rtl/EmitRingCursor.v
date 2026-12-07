(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.String Strings.Ascii Lists.List.
Require Import RingCursor.
Import ListNotations.
Local Open Scope string_scope.
Definition binary op (a b:string) := "(" ++ a ++ " " ++ op ++ " " ++ b ++ ")".
Definition window_sv := window_expr (fun a y n=>"(" ++ a ++ " ? " ++ y ++ " : " ++ n ++ ")")
  (binary "&&") (binary "<=") (binary "-") "64'd64" "IS_CONSUMER" "candidate" "device_position".
Definition signal p := match p with
  | Clear=>"clear" | Open=>"open_session" | AtLow=>"low_write" | AtHigh=>"high_write"
  | Whole=>"whole" | Valid=>"have_low" | Forward=>"(candidate >= published_position)"
  | Window=>"in_window" end.
Definition label a := match a with Reset=>"RESET" | Hold=>"HOLD" | Forget=>"FORGET"
                                  | Stage=>"STAGE" | Commit=>"COMMIT" end.
Fixpoint mux t := match t with Act a=>label a | If p y n=>
  "(" ++ signal p ++ " ? " ++ mux y ++ " : " ++ mux n ++ ")" end.
Definition assign (lhs rhs:string) := if String.eqb lhs rhs then "" else lhs ++ " <= " ++ rhs ++ "; ".
Definition writes a := assignments
  (fun p l b => assign "published_position" p ++ assign "shadow" l ++ assign "have_low" b)
  "published_position" "64'd0" "candidate" "shadow" "producer_data" "have_low" "1'b0" "1'b1" a.
Definition arm a := "      " ++ label a ++ ": begin " ++ writes a ++ "end".
Definition actions := [Reset;Hold;Forget;Stage;Commit].
Definition source := String.concat (String (ascii_of_nat 10) EmptyString)
  (["module tidefs_ring_cursor #(parameter [11:0] LOW=12'h050, parameter IS_CONSUMER=0)(";
    "  input wire clk, clear, open_session, addressed, producer_write,";
    "  input wire [11:0] producer_address, input wire [31:0] producer_data,";
    "  input wire [3:0] producer_strobe, input wire [63:0] device_position,";
    "  output reg [63:0] published_position, output wire producer_write_ok);";
    "  reg [31:0] shadow; reg have_low;";
    "  wire low_write = addressed && producer_write && producer_address == LOW;";
    "  wire high_write = addressed && producer_write && producer_address == (LOW + 12'd4);";
    "  wire whole = producer_strobe == 4'b1111;";
    "  wire [63:0] candidate = {producer_data,shadow};";
    ("  wire in_window = " ++ window_sv ++ ";")%string;
    "  localparam [2:0] RESET=0, HOLD=1, FORGET=2, STAGE=3, COMMIT=4;";
    ("  wire [2:0] action = " ++ mux rule ++ ";")%string;
    ("  assign producer_write_ok = " ++ String.concat " || "
       (map (fun a=>"(action == " ++ label a ++ ")") (filter accepted actions)) ++ ";")%string;
    "  always @(posedge clk) begin"; "    case (action)"] ++ map arm actions ++
   ["    endcase"; "  end"; "endmodule";""])%list.
Set Printing Width 100000.
Redirect "ring_cursor_rtl" Eval vm_compute in source.
