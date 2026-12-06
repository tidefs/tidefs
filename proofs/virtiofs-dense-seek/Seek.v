(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String Numbers.DecimalString.
From TideGuest Require Import DenseSeek.
Import ListNotations.
Local Open Scope N_scope.
Definition select (w:N) := if w=?3 then Some Data else if w=?4 then Some Hole else None.
Inductive guard := Owner | Handle | Plain.
Definition rules := [(Owner,13);(Handle,9);(Plain,22)].
Definition ok (o h:bool) pad whence off g := match g with Owner=>o|Handle=>h|Plain=>(pad=?0) && (match select whence with Some _=>true|None=>false end) && (off <? 2^63) end.
Fixpoint first (f:guard->bool) (rs:list (guard*N)) := match rs with []=>None|(g,e)::rest=>if f g then first f rest else Some e end.
Definition gate o h pad w off := first (ok o h pad w off) rules.
Lemma pass_or_next b (v:option N) e : (if (b:bool) then v else Some e)=None <-> b=true /\ v=None.
Proof. destruct b;intuition discriminate. Qed.
Lemma select_ok w : (match select w with Some _=>true|None=>false end)=true <-> w=3 \/ w=4.
Proof. unfold select;destruct (w=?3) eqn:A.
 - apply N.eqb_eq in A;intuition.
 - apply N.eqb_neq in A;destruct (w=?4) eqn:B.
   + apply N.eqb_eq in B;intuition.
   + apply N.eqb_neq in B;intuition congruence.
Qed.
Theorem admitted o h pad w off : gate o h pad w off=None <-> o=true /\ h=true /\ pad=0 /\ (w=3 \/ w=4) /\ off<2^63.
Proof. unfold gate,rules;cbn [first];rewrite !pass_or_next;cbn [ok];rewrite !andb_true_iff,N.eqb_eq,select_ok,N.ltb_lt;tauto. Qed.
Open Scope string_scope.
Definition cond g := match g with Owner=>"owner != request_owner"|Handle=>"!held"|Plain=>"padding != 0 || region.is_none() || offset > i64::MAX as u64" end.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Fixpoint gates (rs:list (guard*N)) := match rs with []=>"{ None }" | (g,e)::rest=>"if "++cond g++" { Some("++digits e++") } else "++gates rest end.
Redirect "seek-gate" Eval vm_compute in gates rules.
Definition name k := match k with Data=>"FileRegion::Data"|Hole=>"FileRegion::Hole" end.
Definition region r := match r with Some k=>"Some("++name k++")"|None=>"None" end.
Redirect "seek-region" Eval vm_compute in
  ("match whence { 3 => "++region (select 3)++", 4 => "++region (select 4)++", _ => "++region (select 0)++" }").
