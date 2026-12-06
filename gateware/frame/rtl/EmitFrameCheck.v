(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Lower the actual three combinational circuit trees. Unsupported nodes
   propagate None: no fallback to zero and no verbatim source annotations. *)
From Koika Require Import CircuitSemantics.
Require Import FrameCheck.
From Coq Require Import Strings.String Strings.Ascii Numbers.DecimalString.
Import ListNotations.
Local Open Scope string_scope.
Definition dec n := NilZero.string_of_uint (N.to_uint n).
Definition natdec n := dec (N.of_nat n).
Definition nl := String (ascii_of_nat 10) EmptyString.
Definition pin_id p := match p with
 | Beat=>"beat" | Index=>"beat_index" | Kind=>"kind_id" | Length=>"payload_len"
 | Object=>"object_id" | Version=>"version_id" | Ordinal=>"ordinal_id" | Dataset=>"dataset_id"
 | SeenHeaderError=>"seen_header" | SeenPaddingError=>"seen_padding" | Received=>"received"
 | ExpectedHash=>"expected_hash" | ActualHash=>"actual_hash" | HashDone=>"hash_done" end.
Definition binary op a b := "(" ++ a ++ " " ++ op ++ " " ++ b ++ ")".
Definition sized (n:nat) e := natdec n ++ "'(" ++ e ++ ")".
Fixpoint lower {n} (c:wire n) : option string :=
 match c with
 | CReadRegister p => Some (pin_id p)
 | @CConst _ _ _ _ _ _ sz x => Some (natdec sz ++ "'d" ++ dec (Bits.to_N x))
 | CMux s a b => match lower s, lower a, lower b with
   | Some i,Some x,Some y=>Some ("(" ++ i ++ " ? " ++ x ++ " : " ++ y ++ ")") | _,_,_=>None end
 | CUnop (PrimTyped.Slice src pos len) a => match lower a with
   | Some x=>Some (sized len (binary ">>" (sized src x) (natdec pos))) | None=>None end
 | CBinop f a b => match lower a,lower b with
   | Some x,Some y=>match f with
     | PrimTyped.EqBits _ neg=>Some (binary (if neg then "!=" else "==") x y)
     | PrimTyped.And _=>Some (binary "&" x y) | PrimTyped.Or _=>Some (binary "|" x y)
     | PrimTyped.Concat _ _=>Some ("{" ++ x ++ ", " ++ y ++ "}")
     | PrimTyped.Plus sz=>Some (sized sz (binary "+" x y))
     | PrimTyped.Compare false cGt _=>Some (binary ">" x y)
     | PrimTyped.Compare false cGe _=>Some (binary ">=" x y)
     | _=>None end | _,_=>None end
 | _=>None end.
Definition input_decl p := "  input wire [" ++ natdec (Nat.pred (width p)) ++ ":0] " ++ pin_id p ++ "," ++ nl.
Definition source := match lower header_error,lower padding_error,lower verdict with
 | Some h,Some p,Some v=>Some ("module tidefs_frame_check(" ++ nl ++
   String.concat "" (List.map input_decl [Beat;Index;Kind;Length;Object;Version;Ordinal;Dataset;SeenHeaderError;SeenPaddingError;Received;ExpectedHash;ActualHash;HashDone]) ++
   "  output wire header_error, padding_error," ++ nl ++ "  output wire [2:0] verdict);" ++ nl ++
   "  assign header_error = " ++ h ++ ";" ++ nl ++ "  assign padding_error = " ++ p ++ ";" ++ nl ++
   "  assign verdict = " ++ v ++ ";" ++ nl ++ "endmodule" ++ nl)
 | _,_,_=>None end.
(* Fail compilation if a future circuit grows outside this emitter's subset. *)
Example can_lower : match source with Some _=>true | None=>false end = true.
Proof. vm_compute. reflexivity. Qed.
Set Printing Width 100000.
Redirect "frame_rtl" Eval vm_compute in match source with Some s=>s | None=>"" end.
