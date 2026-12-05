(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require EditBytes EditLayout PoolTrace VolumeMapWrite FilesystemTrace.
Import ListNotations.
Definition ends_with {T} (pred:T->T) (div:T->T->T) page start stop := (div start page,div (pred stop) page).
Definition ordinals page start span := match span with 0=>[]|S _=>let '(a,b):=ends_with Nat.pred Nat.div page start (start+span) in seq a (S b-a) end.
Lemma indices page start span i : 0<page -> In i (ordinals page start span) <->
 0<span /\ i*page<start+span /\ start<(S i)*page.
Proof. intro P;destruct span as [|n];[cbn;lia|]. unfold ordinals,ends_with;rewrite in_seq.
 assert (A:start/page <= Nat.pred (start+S n)/page) by (apply Nat.Div0.div_le_mono;lia).
 pose proof (Nat.div_mod start page ltac:(lia));pose proof (Nat.mod_upper_bound start page ltac:(lia));
 pose proof (Nat.div_mod (Nat.pred (start+S n)) page ltac:(lia));pose proof (Nat.mod_upper_bound (Nat.pred (start+S n)) page ltac:(lia));nia. Qed.
Lemma no_repeats page start span : NoDup (ordinals page start span).
Proof. destruct span;[constructor|apply seq_NoDup]. Qed.
Definition endpoints_with {T} (high low add:T->T->T) base width start stop := (high start base,low stop (add base width)).
Definition endpoints := endpoints_with Nat.max Nat.min Nat.add.
Definition width := EditLayout.width_at.
Lemma piece_bounds page cap start span i : 0<page -> start+span<=cap -> In i (ordinals page start span) ->
 let base:=i*page in let w:=width page cap i in let '(lo,hi):=endpoints base w start (start+span) in
 base<cap /\ base+w<=cap /\ lo<hi /\ (lo-base)+(hi-lo)<=w /\ (lo-start)+(hi-lo)<=span.
Proof. intros P B H;apply indices in H;unfold endpoints,endpoints_with,width,EditLayout.width_at,EditLayout.width_with;nia. Qed.
Section Edit.
Context {A:Type} (zero:A).
Definition piece page cap start (input old:list A) i := let base:=i*page in let w:=width page cap i in
 let '(lo,hi):=endpoints base w start (start+length input) in let '(dst,src,n):=EditBytes.offsets base start lo hi in
 EditBytes.patch dst (EditBytes.part src n input) old.
Lemma piece_exact page cap start input old i : 0<page -> start+length input<=cap -> In i (ordinals page start (length input)) -> length old=width page cap i ->
 length (piece page cap start input old i)=length old /\ forall j,j<length old -> nth j (piece page cap start input old i) zero=
 if (start<=?i*page+j) && (i*page+j<?start+length input) then nth (i*page+j-start) input zero else nth j old zero.
Proof. intros P B I L;pose proof (piece_bounds _ _ _ _ _ P B I) as E. unfold piece,endpoints,endpoints_with,EditBytes.offsets,EditBytes.offsets_with in *;cbv zeta in *.
 set (base:=i*page) in *;set (w:=width page cap i) in *;set (lo:=Nat.max start base) in *;set (hi:=Nat.min (start+length input) (base+w)) in *.
 assert (K:length (EditBytes.part (lo-start) (hi-lo) input)=hi-lo) by (apply EditBytes.part_length;lia).
 split;[apply EditBytes.patch_length;lia|]. intros j J;rewrite EditBytes.patch_nth by lia;rewrite K.
 assert (R:((lo-base<=?j) && (j<?lo-base+(hi-lo)))%bool=((start<=?base+j) && (base+j<?start+length input))%bool).
 { unfold lo,hi in *;repeat match goal with |-context[Nat.leb ?a ?b]=>destruct (Nat.leb_spec a b)| |-context[Nat.ltb ?a ?b]=>destruct (Nat.ltb_spec a b) end;cbn;lia || reflexivity. }
 rewrite <-R;destruct (_ && _) eqn:T;auto;apply andb_true_iff in T as [D N];apply Nat.leb_le in D;apply Nat.ltb_lt in N;rewrite EditBytes.part_nth by lia;f_equal;unfold lo in *;lia. Qed.
Variable prior:nat->option (list A).
Definition prepare page cap start input i := match prior i with None=>None|Some old=>
 if length old=?width page cap i then Some (i,piece page cap start input old i) else None end.
Definition plan page cap start input := PoolTrace.collect (prepare page cap start input) (ordinals page start (length input)).
Fixpoint overlay (updates:list (nat*list A)) i := match updates with []=>prior i |(j,bs)::rest=>if i=?j then Some bs else overlay rest i end.
Lemma overlay_exact page cap start input ids us i : PoolTrace.collect (prepare page cap start input) ids=Some us ->
 (In i ids -> exists old,prior i=Some old /\ length old=width page cap i /\ overlay us i=Some (piece page cap start input old i)) /\ (~In i ids -> overlay us i=prior i).
Proof. revert us;induction ids as [|j rest IH];intros us C;[injection C as <-;cbn;tauto|]. cbn [PoolTrace.collect] in C;unfold prepare at 1 in C.
 destruct (prior j) as [old|] eqn:O;try discriminate;destruct (length old=?width page cap j) eqn:L;try discriminate;destruct (PoolTrace.collect _ rest) as [rs|] eqn:T;try discriminate;injection C as <-.
 apply Nat.eqb_eq in L;destruct (IH _ eq_refl) as [InT OutT];cbn [overlay In];destruct (Nat.eqb_spec i j) as [->|Ne].
 - split;[intros _;exists old;auto|intros N;exfalso;apply N;now left].
 - split;[intros [Eq|I];[congruence|auto]|intros N;apply OutT;intro I;apply N;now right]. Qed.
Theorem bytes_after page cap start input us q : 0<page -> start+length input<=cap -> q<cap -> plan page cap start input=Some us ->
 option_map (fun bytes=>nth (q mod page) bytes zero) (overlay us (q/page))=
 if (start<=?q) && (q<?start+length input) then Some (nth (q-start) input zero) else option_map (fun bytes=>nth (q mod page) bytes zero) (prior (q/page)).
Proof. intros P B Q C;pose proof (overlay_exact _ _ _ _ _ _ (q/page) C) as [Hit Miss];pose proof (Nat.div_mod q page ltac:(lia)) as D;pose proof (Nat.mod_upper_bound q page ltac:(lia)) as R.
 destruct (in_dec Nat.eq_dec (q/page) (ordinals page start (length input))) as [I|I].
 - destruct (Hit I) as (old&O&L&U);rewrite O,U;cbn [option_map];assert (J:q mod page<length old) by (rewrite L;unfold width,EditLayout.width_at,EditLayout.width_with;nia).
   rewrite (proj2 (piece_exact _ _ _ _ _ _ P B I L) _ J);replace (q/page*page+q mod page) with q by nia;destruct (_ && _);reflexivity.
 - rewrite (Miss I);destruct (_ && _) eqn:G;auto;apply andb_true_iff in G as [S E];apply Nat.leb_le in S;apply Nat.ltb_lt in E;exfalso;apply I;apply indices;nia. Qed.
Theorem input_failure page cap start input i : In i (ordinals page start (length input)) ->
 (prior i=None \/ exists old,prior i=Some old /\ length old<>width page cap i) -> plan page cap start input=None.
Proof. intros I F;unfold plan;destruct (PoolTrace.collect _ _) as [us|] eqn:R;auto;destruct (PoolTrace.every_occurrence _ _ _ _ R I) as (u&_&G);unfold prepare in G;destruct F as [N|(old&O&L)];[rewrite N in G|apply Nat.eqb_neq in L;rewrite O,L in G];discriminate. Qed.
End Edit.
(* Missing map entries, not failed reads of mapped frames, supply zeros. *)
Definition disk_prior hash disk m size cache page cap i := match VolumeMapWrite.lookup (N.of_nat i) cache with
 |Some x=>FilesystemTrace.fetch hash disk m size (VolumeMapWrite.place x) |None=>Some (repeat 0%N (width page cap i)) end.
Corollary sparse_after hash disk m size cache page cap start input us q : 0<page -> start+length input<=cap -> q<cap ->
 plan (disk_prior hash disk m size cache page cap) page cap start input=Some us -> VolumeMapWrite.lookup (N.of_nat (q/page)) cache=None ->
 option_map (fun bytes=>nth (q mod page) bytes 0%N) (overlay (disk_prior hash disk m size cache page cap) us (q/page))=
 Some (if (start<=?q) && (q<?start+length input) then nth (q-start) input 0%N else 0%N).
Proof. intros P B Q C Hole;rewrite bytes_after with (start:=start) (input:=input) (cap:=cap) by assumption;unfold disk_prior;rewrite Hole;destruct (_ && _);cbn [option_map];auto;now rewrite nth_repeat. Qed.

Lemma planned_ids {A} (prior:nat->option (list A)) page cap start input ids us :
 PoolTrace.collect (prepare prior page cap start input) ids=Some us -> map fst us=ids.
Proof. revert us;induction ids as [|i rest IH];intros us C;[injection C as <-;reflexivity|]. cbn [PoolTrace.collect] in C.
 unfold prepare at 1 in C;destruct (prior i) as [old|];try discriminate;destruct (_=?_);try discriminate;destruct (PoolTrace.collect _ _) as [xs|] eqn:E;try discriminate;injection C as <-;cbn;f_equal;now apply IH. Qed.
Lemma plan_succeeds {A} (prior:nat->option (list A)) page cap start input :
 (forall i,In i (ordinals page start (length input))->exists old,prior i=Some old /\ length old=width page cap i) -> exists us,plan prior page cap start input=Some us.
Proof. unfold plan;generalize (ordinals page start (length input));intros ids;induction ids as [|i rest IH];intro Ready;[exists [];reflexivity|].
 destruct (Ready i (in_eq _ _)) as (b&O&L);destruct (IH ltac:(intros;apply Ready;now right)) as [us T];cbn [PoolTrace.collect];unfold prepare at 1;rewrite O,L,Nat.eqb_refl,T;eexists;reflexivity. Qed.
(* Install returned placements in ascending write order. The frame readback
   and preservation of old slots in the final medium are explicit premises,
   not consequences of successful OS writes. *)
Section Install.
Context {A P:Type} (read:P->option (list A)) (old:nat->option P) (prior:nat->option (list A)) (holes:nat->list A).
Definition view (m:nat->option P) i := match m i with Some p=>read p|None=>Some (holes i) end.
Fixpoint install (m:nat->option P) (ps:list (nat*P)) := match ps with []=>m |(j,p)::rest=>install (fun i=>if i=?j then Some p else m i) rest end.
Lemma install_untouched ps m i : ~In i (map fst ps) -> install m ps i=m i.
Proof. revert m;induction ps as [|[j p] ps IH];cbn;intros m N;auto;rewrite IH by tauto;destruct (Nat.eqb_spec i j);intuition congruence. Qed.
Definition records (u:nat*list A) (p:nat*P) := fst u=fst p /\ read (snd p)=Some (snd u).
Lemma record_ids us ps : Forall2 records us ps -> map fst us=map fst ps.
Proof. induction 1;cbn;auto;destruct H;congruence. Qed.
(* Touched entries shadow the old map, so this part requires no old-read hypothesis. *)
Lemma installed us ps : Forall2 records us ps -> NoDup (map fst us) -> forall m i,
 In i (map fst us) -> view (install m ps) i=overlay prior us i.
Proof. induction 1 as [|[a bs] [j p] us ps [E R] Rest IH];intros U m i I;[contradiction|]. cbn [fst snd] in E,R;subst a. inversion U as [|? ? Fresh Nd];subst.
 cbn [In map fst overlay install] in *;destruct (Nat.eqb_spec i j) as [->|Ne].
 - unfold view;rewrite install_untouched;[now rewrite Nat.eqb_refl|rewrite <-(record_ids _ _ Rest);auto].
 - apply IH;intuition congruence. Qed.
Theorem placement_readback zero page cap start input us ps q : 0<page -> start+length input<=cap -> q<cap -> plan prior page cap start input=Some us ->
 Forall2 records us ps -> (forall i,~In i (map fst us)->view old i=prior i) ->
 option_map (fun bytes=>nth (q mod page) bytes zero) (view (install old ps) (q/page))=
 if (start<=?q) && (q<?start+length input) then Some (nth (q-start) input zero) else option_map (fun bytes=>nth (q mod page) bytes zero) (prior (q/page)).
Proof. intros P0 B Q C Read Preserve;rewrite <-(bytes_after zero prior page cap start input us q P0 B Q C);f_equal.
 pose proof (planned_ids _ _ _ _ _ _ _ C) as Ids. destruct (in_dec Nat.eq_dec (q/page) (map fst us)) as [I|I].
 - apply installed;auto;rewrite Ids;apply no_repeats.
 - assert (O:overlay prior us (q/page)=prior (q/page)) by (apply (proj2 (overlay_exact prior _ _ _ _ _ _ _ C));now rewrite <-Ids).
   rewrite O,<-Preserve by assumption;unfold view;rewrite install_untouched;[reflexivity|rewrite <-(record_ids _ _ Read);auto]. Qed.
End Install.
