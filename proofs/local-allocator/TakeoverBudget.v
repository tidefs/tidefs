(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia.
Require ImportScan.
Import ListNotations.
Open Scope bool_scope.

(* The limit is inclusive. A takeover needs one successor generation; a
   nonempty requested mutation also needs the successor after that. *)
Definition bump limit tip frames := if tip <? limit then
 if (frames =? 0) || (S tip <? limit) then Some (S tip) else None else None.
Definition revisions tip frames := S tip + (if frames =? 0 then 0 else 1).
Lemma bump_exact limit tip frames g : bump limit tip frames=Some g <->
 g=S tip /\ revisions tip frames<=limit.
Proof. unfold bump,revisions;destruct (tip<?limit) eqn:B;destruct (frames=?0);destruct (S tip<?limit) eqn:G;
 cbn; (apply Nat.ltb_lt in B || apply Nat.ltb_ge in B); (apply Nat.ltb_lt in G || apply Nat.ltb_ge in G). all: split;[intros H;try discriminate;inversion H;lia|intros [-> R];try reflexivity;lia]. Qed.

Definition changed start next := negb (start=?next).
Definition cost block start next := if changed start next then block else 0.
Record space := Space { skipped:nat; available:option nat }.
Definition measure block start next end_ := if (start<=?next) && (next<=?end_) then
 let fee:=cost block start next in Some (Space (next-start) (if fee<=?end_-next then Some (end_-next-fee) else None)) else None.
Definition admits block s frames := match available s with None=>false | Some bytes=>frames<=?bytes/block end.
Lemma fits_div bytes block frames : 0<block -> (frames<=bytes/block <-> frames*block<=bytes).
Proof. intros B;pose proof (Nat.div_mod bytes block ltac:(lia));pose proof (Nat.mod_upper_bound bytes block ltac:(lia));split;intro;nia. Qed.
Theorem measure_exact block start next end_ s : measure block start next end_=Some s ->
 start<=next<=end_ /\ start+skipped s=next /\
 (forall free,available s=Some free <-> next+cost block start next+free=end_) /\
 (available s=None <-> end_<next+cost block start next).
Proof. unfold measure;destruct ((start<=?next)&&(next<=?end_))%bool eqn:B;try discriminate;apply Bool.andb_true_iff in B as [L H];apply Nat.leb_le in L,H.
 destruct (cost block start next<=?end_-next) eqn:C;intros [= <-];cbn [skipped available];(apply Nat.leb_le in C || apply Nat.leb_gt in C);repeat split;intros;try discriminate;try congruence;try lia;[injection H0;lia|f_equal;lia]. Qed.
Theorem budget_exact block start next end_ s frames : 0<block -> measure block start next end_=Some s ->
 (admits block s frames=true <-> next+cost block start next+frames*block<=end_).
Proof. intros B E;destruct (measure_exact _ _ _ _ _ E) as (_&_&F&N). unfold admits;destruct (available s) as [bytes|] eqn:A.
 - destruct (F bytes) as [F1 _];specialize (F1 eq_refl);rewrite Nat.leb_le,fits_div by auto;lia.
 - pose proof (proj1 N eq_refl) as Bounds. split;[discriminate|lia]. Qed.
Record permit := Permit { generation:nat; offset:nat; rewrite_allocator:bool }.
Inductive denial := Generation | Scan | Geometry | NoSpace.
Inductive answer := Refused (reason:denial) | Ready (p:permit).
Definition plan limit block tip frames start end_ (scan:unit->option nat) :=
 match bump limit tip frames with None=>Refused Generation | Some g=>
 match scan tt with None=>Refused Scan | Some next=> match measure block start next end_ with
 | None=>Refused Geometry | Some s=>if admits block s frames then Ready (Permit g next (changed start next)) else Refused NoSpace end end end.
Theorem plan_exact limit block tip frames start end_ scan p : 0<block ->
 (plan limit block tip frames start end_ scan=Ready p <-> exists next,scan tt=Some next /\ start<=next<=end_ /\
 revisions tip frames<=limit /\ next+cost block start next+frames*block<=end_ /\ p=Permit (S tip) next (changed start next)).
Proof. intro B;split.
 - unfold plan;destruct (bump _ _ _) as [g|] eqn:G;try discriminate;apply bump_exact in G as [-> R].
 destruct (scan tt) as [next|] eqn:Sc;try discriminate;destruct (measure _ _ _ _) as [s|] eqn:M;try discriminate;
 destruct (admits _ _ _) eqn:A;try discriminate;intros [= <-]. exists next;pose proof (measure_exact _ _ _ _ _ M) as [O _];apply (budget_exact _ _ _ _ _ _ B M) in A;auto.
 - intros (next&Sc&[O1 O2]&R&F&->);unfold plan;rewrite (proj2 (bump_exact _ _ _ _) (conj eq_refl R)),Sc.
 assert (M:exists s, measure block start next end_=Some s) by (unfold measure;rewrite (proj2 (Nat.leb_le _ _) O1),(proj2 (Nat.leb_le _ _) O2);eexists;reflexivity).
 destruct M as [s M];rewrite M,(proj2 (budget_exact _ _ _ _ _ _ B M) F);reflexivity. Qed.

(* The only consumer allowed to repair roots or append a frame receives a
   permit. A preflight refusal cannot call it, irrespective of its behavior. *)
Inductive event := Invoke (p:permit).
Definition gate {A} (decision:answer) (write:permit->A) : list event*(denial+A) :=
 match decision with Refused r=>([],inl r) | Ready p=>([Invoke p],inr (write p)) end.
Theorem effects_iff {A} limit block tip frames start end_ scan (write:permit->A) p : 0<block ->
 (fst (gate (plan limit block tip frames start end_ scan) write)=[Invoke p] <-> exists next,scan tt=Some next /\
 start<=next<=end_ /\ revisions tip frames<=limit /\ next+cost block start next+frames*block<=end_ /\ p=Permit (S tip) next (changed start next)).
Proof. intro B;rewrite <-(plan_exact _ _ _ _ _ _ _ _ B);destruct (plan _ _ _ _ _ _ _);cbn;split;congruence. Qed.

(* The scan and the budget use the very same offset. This also excludes an
   older, cheaper frontier that would overlap a nonzero abandoned byte. *)
Theorem scanned_permit disk read seek cap width start end_ tip frames limit p :
 ImportScan.faithful_read disk read -> ImportScan.faithful_holes disk seek ->
 plan limit (S width) tip frames start end_ (fun _=>ImportScan.import_scan cap seek read start end_ width)=Ready p ->
 offset p=Abandoned.align_end width (Abandoned.dense (ImportScan.region disk start (end_-start)) start start) /\
 offset p+cost (S width) start (offset p)+frames*(S width)<=end_ /\ generation p=S tip /\ revisions tip frames<=limit.
Proof. intros R H E;apply (plan_exact _ (S width) _ _ _ _ _ _ (Nat.lt_0_succ width)) in E as (next&Sc&Bounds&Gen&Fits&->).
 cbn [offset generation];pose proof (ImportScan.same_as_full_read _ _ _ _ _ _ _ _ R H Sc);auto. Qed.

(* A renderer uses the same comparisons and operands instead of a separate
   hand-maintained table of capacity tests. Machine subtraction is checked. *)
Inductive field := First | Next | End | Block | Bytes | Frames | G | Limit.
Inductive pred := NotEqual (a b:field) | More (a b:field) | NoNextGeneration | InsufficientFrames.
Definition eval (env:field->nat) p := match p with NotEqual a b=> negb (env a=?env b) | More a b=>env b<?env a |
 NoNextGeneration=>negb (env Frames=?0) && (env G=?env Limit) | InsufficientFrames=>env Bytes/env Block <?env Frames end.
Definition invalid_geometry := [More First Next;More Next End].
Lemma arithmetic_guards env :
 (existsb (eval env) invalid_geometry=false <-> env First<=env Next<=env End) /\
 (eval env (NotEqual First Next)=changed (env First) (env Next)) /\
 (eval env InsufficientFrames=false <-> env Frames<=env Bytes/env Block).
Proof. unfold invalid_geometry,changed;cbn [existsb eval];rewrite !Bool.orb_false_iff,!Nat.ltb_ge;tauto. Qed.
Lemma revision_guard env : env G<=env Limit -> (eval env NoNextGeneration=false <-> env G+(if env Frames=?0 then 0 else 1)<=env Limit).
Proof. intro L;cbn [eval];destruct (env Frames=?0);destruct (env G=?env Limit) eqn:E;cbn; (apply Nat.eqb_eq in E || apply Nat.eqb_neq in E);split;intros;try discriminate;try reflexivity;lia. Qed.
