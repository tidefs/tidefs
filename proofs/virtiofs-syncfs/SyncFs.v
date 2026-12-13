(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Strings.String Numbers.DecimalString.
Local Open Scope N_scope.
(* The outer parser has already checked the opcode and extents. A successful
   backend barrier covers this attachment. Publication may still be refused. *)
Definition admit (owner:bool) (root pad:N) : option N :=
  if negb owner then Some 13 else if (root =? 1) && (pad =? 0) then None else Some 22.
Definition status owner root pad (confirmed:bool) : N :=
  match admit owner root pad with
  | Some err => err | None => if confirmed then 0 else 5 end.
Theorem issue_exact o r p : admit o r p=None <-> o=true /\ r=1 /\ p=0.
Proof. unfold admit. destruct o, (N.eqb_spec r 1), (N.eqb_spec p 0); cbn; intuition congruence. Qed.
Theorem success_exact o r p ok : status o r p ok=0 <->
  o=true /\ r=1 /\ p=0 /\ ok=true.
Proof. unfold status,admit. destruct o,ok,(N.eqb_spec r 1),(N.eqb_spec p 0); cbn; intuition congruence. Qed.
Theorem failed_barrier o r p : admit o r p=None -> status o r p false=5.
Proof. unfold status. intros ->. reflexivity. Qed.
Open Scope string_scope.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Set Printing Width 1000.
Redirect "syncfs-status" Eval vm_compute in
  ("if request_owner != owner { "++digits(status false 1 0 true)++
   " } else if node != 1 || padding != 0 { "++digits(status true 1 1 true)++
   " } else if view.barrier(None).is_err() { "++digits(status true 1 0 false)++
   " } else { "++digits(status true 1 0 true)++" }").
