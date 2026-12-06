(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope N_scope.
(* The pinned file profile reports all bytes as data. It does not expose a
   physical allocation map or use zero-valued payload bytes to infer holes. *)
Inductive origin := Data | Hole.
Definition select (w:N) := if w=?3 then Some Data else if w=?4 then Some Hole else None.
Definition position size off origin := if off <? size then Some (match origin with Data=>off | Hole=>size end) else None.
Theorem past_end size off k : position size off k=None <-> size<=off.
Proof. unfold position; destruct (off <? size) eqn:E;[apply N.ltb_lt in E|apply N.ltb_ge in E];split;intros;try discriminate;try reflexivity;lia. Qed.
Theorem dense_data size off : off<size -> position size off Data=Some off.
Proof. unfold position;intro H;apply N.ltb_lt in H;rewrite H;reflexivity. Qed.
Theorem only_hole size off : off<size -> position size off Hole=Some size.
Proof. unfold position;intro H;apply N.ltb_lt in H;rewrite H;reflexivity. Qed.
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
(* The same branching program is interpreted for the proof and rendered for
   Rust. The caller has already checked that whence selects an origin. *)
Inductive atom := AtEnd | WantData.
Inductive program := NoPosition | Return (k:origin) | Branch (a:atom) (yes no:program).
Definition seek := Branch AtEnd NoPosition (Branch WantData (Return Data) (Return Hole)).
Fixpoint run p size off w := match p with NoPosition=>None | Return Data=>Some off | Return Hole=>Some size
 | Branch a y n=>if (match a with AtEnd=>size<=?off|WantData=>w=?3 end) then run y size off w else run n size off w end.
Theorem program_exact size off w k : select w=Some k -> run seek size off w=position size off k.
Proof. unfold select,seek,position;cbn [run];destruct (w=?3),(w=?4);try discriminate;intros E;inversion E;subst;destruct (size<=?off) eqn:L,(off<?size) eqn:R;try reflexivity;try apply N.leb_le in L;try apply N.leb_gt in L;try apply N.ltb_lt in R;try apply N.ltb_ge in R;lia. Qed.
Open Scope string_scope.
Definition cond g := match g with Owner=>"owner != request_owner"|Handle=>"!held"|Plain=>"padding != 0 || !matches!(whence, 3 | 4) || offset > i64::MAX as u64" end.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Fixpoint gates (rs:list (guard*N)) := match rs with []=>"{ None }" | (g,e)::rest=>"if "++cond g++" { Some("++digits e++") } else "++gates rest end.
Redirect "seek-gate" Eval vm_compute in gates rules.
Definition point k := match k with Data=>"offset"|Hole=>"size" end.
Fixpoint render p := match p with NoPosition=>"Err(6)"|Return k=>"Ok("++point k++")"
 | Branch a y n=>"if "++(match a with AtEnd=>"offset >= size"|WantData=>"whence == 3" end)++" { "++render y++" } else "++(match n with Branch _ _ _=>render n|_=>"{ "++render n++" }" end) end.
Redirect "seek-position" Eval vm_compute in render seek.
