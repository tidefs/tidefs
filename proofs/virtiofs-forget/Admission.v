(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool NArith Strings.String Numbers.DecimalString.
From TideGuest Require Import Forget.
Import ListNotations.
Inductive field := Flags | DescLen | WireLen | Opcode | ExtLen | Node | Count.
Definition value q f := match f with Flags=>flags q | DescLen=>desc_len q | WireLen=>wire_len q | Opcode=>opcode q | ExtLen=>extlen q | Node=>node q | Count=>nlookup q end.
Inductive test := Eq (f:field) (n:N) | Positive (f:field).
Definition holds q t := match t with Eq f n=>N.eqb (value q f) n | Positive f=>N.ltb 0 (value q f) end.
Definition desc := [Eq Flags 0; Eq DescLen 48].
Definition body := [Eq WireLen 48; Eq Opcode 2; Eq ExtLen 0; Positive Node; Positive Count].
Theorem parsed_exact q : (forallb (holds q) desc && forallb (holds q) body)%bool=true <-> valid q.
Proof. unfold desc,body,valid;cbn [forallb holds value];rewrite !andb_true_iff,!N.eqb_eq,!N.ltb_lt;tauto. Qed.
Open Scope string_scope.
Definition name f := match f with Flags=>"flags" | DescLen=>"desc_len" | WireLen=>"wire_len" | Opcode=>"opcode" | ExtLen=>"extlen" | Node=>"request.node" | Count=>"request.nlookup" end.
Definition render t := match t with Eq f n=> name f ++ " == " ++ NilZero.string_of_uint (N.to_uint n) | Positive f=>name f ++ " > 0" end.
Definition render_all tests := String.concat " && " (List.map render tests).
Set Printing Width 1000.
Redirect "forget-desc" Eval vm_compute in render_all desc.
Redirect "forget-body" Eval vm_compute in render_all body.
