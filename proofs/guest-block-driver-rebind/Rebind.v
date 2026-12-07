(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Strings.String.
Import ListNotations.
(* Only the guest probe's observations, not the queue protocol or Linux. The
   host supplies the expected identity/geometry/digest, not a value derived
   from the first guest read. A missing serial expectation omits that field. *)
Inductive mark := Before (fields:string) | Removed | After (fields:string) | Done.
Inductive step := ReadBefore | CheckAbsent | ReadAfter | ExitOK.
Definition steps := [ReadBefore;CheckAbsent;ReadAfter;ExitOK].
Definition observation fields s := match s with ReadBefore=>Before fields | CheckAbsent=>Removed
 | ReadAfter=>After fields | ExitOK=>Done end.
Definition wanted fields := List.map (observation fields) steps.
Definition eq_mark (x y:mark) : {x=y}+{x<>y}. Proof. decide equality;apply string_dec. Defined.
Definition pass fields marks (qemu:bool) := qemu && if list_eq_dec eq_mark marks (wanted fields) then true else false.
Theorem pass_exact fields marks q : pass fields marks q=true <-> q=true /\ marks=[Before fields;Removed;After fields;Done].
Proof. unfold pass;destruct q,(list_eq_dec _ _ _);cbn;intuition congruence. Qed.
Theorem independent_second_read fields a b : pass fields [Before a;Removed;After b;Done] true=true -> a=fields /\ b=fields.
Proof. rewrite pass_exact;intros [_ H];inversion H;auto. Qed.
Theorem two_reads_not_enough fields : pass fields [Before fields;After fields;Done] true=false.
Proof. destruct (pass _ _ _) eqn:E;auto;apply pass_exact in E;intuition discriminate. Qed.
Open Scope string_scope.
Definition line s := match s with ReadBefore=>"guest-block before $fields"|CheckAbsent=>"guest-block unbound"|ReadAfter=>"guest-block after $fields"|ExitOK=>"guest-block probe exit=0" end.
Set Printing Width 1000.
Redirect "expected" Eval vm_compute in (String.concat "|" (List.map line steps)).
