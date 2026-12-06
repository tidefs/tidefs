(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Emit the pure round and message wiring used by FrameHash.mix. Typed
   lexical references resolve to the original input or a fresh named wire;
   source identifiers are never interpolated into SystemVerilog. *)
From Koika Require Import LoweredSemantics Lowering TypeInference Desugaring.
Require Import FrameHash.
From Coq Require Import Strings.String Strings.Ascii Numbers.DecimalString.
Import ListNotations.
Local Open Scope string_scope.
Local Notation act := (LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma)).
Definition decimal n := NilZero.string_of_uint (Nat.to_uint n).
Definition newline := String (ascii_of_nat 10) EmptyString.
Definition sized n text := decimal n ++ "'(" ++ text ++ ")".
Record fragment := Frag { next_wire:nat; declarations:list string; expression:string }.
Definition comb op a b := "(" ++ a ++ " " ++ op ++ " " ++ b ++ ")".
Fixpoint emit {sig n} (term:act sig n) (env:list string) (fresh:nat) : option fragment :=
 match term with
 | LoweredSyntax.Var _ ref => option_map (Frag fresh []) (List.nth_error env (member_idx ref))
 | LoweredSyntax.APos _ a => emit a env fresh
 | @LoweredSyntax.Bind _ _ _ _ _ _ _ _ w _ a body =>
   match emit a env fresh with None=>None | Some value=>
     let id := "w" ++ decimal (next_wire value) in
     let decl := "  wire [" ++ decimal (Nat.pred w) ++ ":0] " ++ id ++ " = " ++ expression value ++ ";" in
     match emit body (id::env) (S (next_wire value)) with None=>None | Some rest=>
       Some (Frag (next_wire rest) (List.app (declarations value) (decl::declarations rest)) (expression rest)) end end
 | LoweredSyntax.Unop (PrimTyped.Slice src pos len) a =>
   match emit a env fresh with None=>None | Some v=>Some (Frag (next_wire v) (declarations v)
     (sized len (comb ">>" (sized src (expression v)) (decimal pos)))) end
 | LoweredSyntax.Binop f a b =>
   match emit a env fresh with None=>None | Some x=>match emit b env (next_wire x) with None=>None | Some y=>
     let left := expression x in let right := expression y in
     let result := match f with
      | PrimTyped.Plus sz=>Some (sized sz (comb "+" left right))
      | PrimTyped.Xor _=>Some (comb "^" left right)
      | PrimTyped.Concat _ _=>Some ("{" ++ left ++ ", " ++ right ++ "}")
      | _=>None end in
     option_map (Frag (next_wire y) (List.app (declarations x) (declarations y))) result end end
 | _=>None end.
Definition round_check := tc_action R Sigma tt [("ss",bits_t 512);("mm",bits_t 512)] (bits_t 512)
 (desugar_action tt (one_round (UVar "ss") (UVar "mm"))).
Definition perm_check := tc_action R Sigma tt [("mm",bits_t 512)] (bits_t 512)
 (desugar_action tt (permute (UVar "mm"))).
Definition round_term := lower_action (extract_success round_check (eq_refl true <: is_success round_check=true)).
Definition perm_term := lower_action (extract_success perm_check (eq_refl true <: is_success perm_check=true)).
Definition source := match emit round_term ["state_in";"message_in"] 0 with None=>None | Some r=>
 match emit perm_term ["message_in"] (next_wire r) with None=>None | Some m=>Some
 (String.concat newline
  (["module tidefs_hash_round("; "  input wire [511:0] state_in, message_in,";
    "  output wire [511:0] state_out, next_message);"] ++ declarations r ++ declarations m ++
   [("  assign state_out = " ++ expression r ++ ";")%string; ("  assign next_message = " ++ expression m ++ ";")%string;
    "endmodule";""])%list) end end.
Example can_lower : match source with Some _=>true | None=>false end = true.
Proof. vm_compute. reflexivity. Qed.
Set Printing Width 100000.
Redirect "round_rtl" Eval vm_compute in match source with Some s=>s | None=>"" end.
