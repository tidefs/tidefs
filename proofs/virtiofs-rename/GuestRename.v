(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Strings.String Numbers.DecimalString.
From TideGuest Require Rename.
Import ListNotations.
Local Open Scope N_scope.
From TideGuest Require Import FileGrants.
Definition gate owner writable grants : option N := if negb owner then Some 13 else
 if negb writable then Some 30 else if permits grants (bit RenameOp) then None else Some 1.
Theorem granted_exact o w g : gate o w g=None <-> o=true /\ w=true /\ permits g (bit RenameOp)=true.
Proof. unfold gate;destruct o,w,(permits g (bit RenameOp));cbn;intuition discriminate. Qed.
(* Use the host model's modes, not a second namespace transition function. *)
Definition modes := [(0,Rename.Replace);(1,Rename.NoReplace);(2,Rename.Exchange)].
Fixpoint decode flags (xs:list (N * Rename.mode)) := match xs with []=>None
 | (n,m)::xs=>if (flags=?n) then Some m else decode flags xs end.
Theorem flags_exact f m : decode f modes=Some m <-> In (f,m) modes.
Proof. unfold modes; simpl; destruct (N.eqb_spec f 0), (N.eqb_spec f 1), (N.eqb_spec f 2); subst; cbn; intuition congruence. Qed.
Theorem noreplace_occupied d : d<>Rename.Vacant -> Rename.plan Rename.NoReplace d=Rename.Exists.
Proof. destruct d;cbn;congruence. Qed.
Local Open Scope string_scope.
Definition variant m := match m with Rename.Replace=>"Replace" | Rename.NoReplace=>"NoReplace" | Rename.Exchange=>"Exchange" end.
Fixpoint arms xs := match xs with nil=>"_ => return Err(22)" | (n,m)::xs=>NilZero.string_of_uint (N.to_uint n) ++ " => RenameMode::" ++ variant m ++ ", " ++ arms xs end.
Set Printing Width 2000.
Redirect "rename-mode" Eval vm_compute in ("match flags { " ++ arms modes ++ " }").
