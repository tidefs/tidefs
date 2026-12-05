(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.Byte NArith List Bool.Bool PeanoNat Lia.
Require Import RootHeader RootReferences.
Import ListNotations.

(* The checksum is a function, not an authenticity assumption. No theorem
   assumes collision resistance, that damaged bytes are always detectable,
   or that a canonical old descriptor is fresh. *)
Definition seal_at := 4064.
Definition message (xs:octets) := firstn seal_at xs.
Definition trailer (xs:octets) := skipn seal_at xs.
Definition empty (xs:octets) := forallb (Byte.eqb x00) xs.
Definition matching hash xs := equal_bytes (trailer xs) (hash (message xs)).
Definition payload c h rs := RootHeader.encode c h ++ wire rs.
Definition serialize hash c h rs := let p := payload c h rs in p ++ hash p.

Inductive stop := Vacant | Damaged | Invalid.
Inductive result := Stop (s:stop) | Valid (h:header) (rs:roots) (tag:octets).
Inductive guard := IsEmpty | WrongSeal.
Definition checks := [(IsEmpty,Vacant);(WrongSeal,Damaged)].
Definition header_fault := Invalid.
Definition body_fault := Invalid.
Definition test hash xs g := match g with IsEmpty => empty xs | WrongSeal => negb (matching hash xs) end.
Fixpoint first_stop hash xs (gs : list (guard * stop)) : option stop := match gs with [] => None | (g,s)::tl =>
  if test hash xs g then Some s else first_stop hash xs tl end.
Definition unpack c hi parity msg tag :=
  match RootHeader.parse c parity (firstn 136 msg) with None=> Stop header_fault | Some h =>
    match parse_body hi (generation h) (skipn 136 msg) with None=>Stop body_fault | Some rs=>Valid h rs tag end end.
Definition classify hash c hi parity xs := match first_stop hash xs checks with
  | Some s => Stop s | None => unpack c hi parity (message xs) (trailer xs) end.
Definition canonical hi parity h rs := legal parity h /\ typed3 rs /\ good hi (generation h) rs.

Lemma header_length c h parity : sized c -> legal parity h -> length (RootHeader.encode c h) = 136.
Proof. intros S [_ [_ [W _]]]; exact (fields_width c h schema S W). Qed.
Lemma wire_length rs : typed3 rs -> length (wire rs) = 3928.
Proof. intros [A [B C]]. unfold wire. rewrite !app_length,!row_width by assumption. rewrite repeat_length. reflexivity. Qed.
Lemma typed_message hash c hi parity h rs : sized c -> canonical hi parity h rs ->
  message (serialize hash c h rs) = payload c h rs /\ trailer (serialize hash c h rs) = hash (payload c h rs).
Proof. intros S [H [T G]]. assert (W : length (payload c h rs) = seal_at) by
    (unfold payload; rewrite app_length,(header_length _ _ _ S H),(wire_length _ T); reflexivity).
  unfold message,trailer,serialize. rewrite <-W,first_segment,skip_segment. auto. Qed.
Lemma not_empty_wire hash c h rs : empty (serialize hash c h rs) = false.
Proof. reflexivity. Qed.
Lemma open_exact c hi parity msg tag h rs tag' : sized c -> length msg = seal_at ->
  (unpack c hi parity msg tag = Valid h rs tag' <-> canonical hi parity h rs /\ msg = payload c h rs /\ tag=tag').
Proof.
  intros S L. assert (HL : length (firstn 136 msg) = 136) by (rewrite firstn_length,L; reflexivity).
  assert (BL : (192 <= length (skipn 136 msg))%nat) by (rewrite skipn_length,L; unfold seal_at; lia).
  split.
  - unfold unpack; destruct (RootHeader.parse _ _ _) as [h0|] eqn:H; try discriminate.
    destruct (parse_body _ _ _) as [r0|] eqn:R; try discriminate. intros [= <- <- <-].
    apply (parse_exact _ _ _ _ S) in H; [|rewrite HL; reflexivity]. destruct H as [Legal [rest Eq]].
    assert (K := header_length _ _ _ S Legal). rewrite Eq,app_length,K in HL.
    assert (Z: length rest = 0) by lia. apply length_zero_iff_nil in Z; subst rest; rewrite app_nil_r in Eq.
    apply body_sound in R as [T [G Wire]]; [|exact BL]. split; [unfold canonical; tauto|].
    split; [|reflexivity]. unfold payload; rewrite <- Eq, <- Wire; apply eq_sym,firstn_skipn.
  - intros [[Legal [T G]] [-> <-]]. unfold unpack,payload.
    pose proof (header_length _ _ _ S Legal) as K. rewrite <-K,first_segment,skip_segment.
    assert (H : RootHeader.parse c parity (RootHeader.encode c h) = Some h).
    { apply (parse_exact _ _ _ _ S); [rewrite K; reflexivity|]. split; [exact Legal|exists []; now rewrite app_nil_r]. }
    rewrite H. assert (R : parse_body hi (generation h) (wire rs) = Some rs) by (apply parse_body_exact; tauto).
    now rewrite R.
Qed.
Theorem sector_exact hash c hi parity xs h rs tag : sized c -> length xs = 4096 ->
  (classify hash c hi parity xs = Valid h rs tag <-> canonical hi parity h rs /\
    xs = serialize hash c h rs /\ tag = hash (payload c h rs)).
Proof.
  intros S L. assert (ML : length (message xs) = seal_at) by (unfold message; rewrite firstn_length,L; reflexivity).
  split.
  - unfold classify,checks; cbn [first_stop test]. destruct (empty xs); try discriminate.
    destruct (matching hash xs) eqn:M; cbn [negb]; try discriminate.
    intro U; apply (open_exact _ _ _ _ _ _ _ _ S ML) in U as [C [P T]].
    unfold matching in M; apply equal_bytes_spec in M. rewrite P in M. split; [exact C|].
    split; [|congruence]. unfold serialize. rewrite <-M,<-P. apply eq_sym,firstn_skipn.
  - intros [C [-> ->]]. unfold classify,checks; cbn [first_stop test]; rewrite not_empty_wire.
    destruct (typed_message hash _ _ _ _ _ S C) as [P T]. unfold matching; rewrite P,T.
    assert (E: equal_bytes (hash (payload c h rs)) (hash (payload c h rs)) = true) by (apply equal_bytes_spec; reflexivity).
    rewrite E; cbn [negb]. apply open_exact; [exact S| |tauto].
    unfold payload. destruct C as [H [Rt _]]. rewrite app_length,(header_length _ _ _ S H),(wire_length _ Rt). reflexivity.
Qed.

Lemma unpack_choices c hi p m t : unpack c hi p m t = Stop Invalid \/ exists h rs, unpack c hi p m t = Valid h rs t.
Proof. unfold unpack; destruct (RootHeader.parse _ _ _) as [h|]; [destruct (parse_body _ _ _) as [rs|]|]; eauto. Qed.
Theorem blank_exact hash c hi p xs : classify hash c hi p xs = Stop Vacant <-> empty xs = true.
Proof.
  unfold classify,checks; cbn [first_stop test]; destruct (empty xs), (matching hash xs); cbn [negb]; try (split; congruence; fail).
  destruct (unpack_choices c hi p (message xs) (trailer xs)) as [U|[h [rs U]]]; rewrite U; split; discriminate.
Qed.
Theorem damaged_exact hash c hi p xs : classify hash c hi p xs = Stop Damaged <-> empty xs = false /\ matching hash xs = false.
Proof.
  unfold classify,checks; cbn [first_stop test]; destruct (empty xs), (matching hash xs); cbn [negb]; try (split; intuition discriminate; fail).
  destruct (unpack_choices c hi p (message xs) (trailer xs)) as [U|[h [rs U]]]; rewrite U; split; intuition discriminate.
Qed.
Theorem invalid_exact hash c hi p xs : sized c -> length xs=4096 ->
  (classify hash c hi p xs = Stop Invalid <-> empty xs=false /\ matching hash xs=true /\
  ~ exists h rs, canonical hi p h rs /\ message xs = payload c h rs).
Proof. intros S L; assert (M:length (message xs)=seal_at) by (unfold message; rewrite firstn_length,L; reflexivity).
  unfold classify,checks; cbn [first_stop test]. destruct (empty xs), (matching hash xs); cbn [negb]; try (split; intuition discriminate; fail).
  split.
  - intros U; split; [reflexivity|]. split; [reflexivity|]. intros [h [rs [C P]]].
    assert (V:unpack c hi p (message xs) (trailer xs)=Valid h rs (trailer xs)) by (apply open_exact; tauto). congruence.
  - intros [_ [_ N]]. destruct (unpack_choices c hi p (message xs) (trailer xs)) as [I|[h [rs V]]]; [exact I|].
    apply (open_exact _ _ _ _ _ _ _ _ S M) in V as [C [P _]]. exfalso; apply N; exists h,rs; split; assumption.
Qed.

(* Concrete digest tokens for the retention model. Equality is faithful for
   fixed-width octet strings; this is not injectivity of the checksum. *)
Definition token xs := N.to_nat (decode_le xs).
Lemma same_word xs ys : length xs = length ys -> decode_le xs = decode_le ys -> xs=ys.
Proof. revert ys; induction xs as [|a xs IH]; intros [|b ys] L E; try discriminate; auto.
  cbn [decode_le] in E. pose proof (Byte.to_N_bounded a); pose proof (Byte.to_N_bounded b).
  assert (T:decode_le xs=decode_le ys) by lia. assert (B:Byte.to_N a=Byte.to_N b) by lia.
  apply (f_equal Byte.of_N) in B; rewrite !Byte.of_to_N in B; injection B as B; f_equal; auto.
Qed.
Lemma token_exact xs ys : length xs=length ys -> (token xs=token ys <-> xs=ys).
Proof. intro L; split; [intro E; apply same_word; auto; now apply N2Nat.inj|intros ->; reflexivity]. Qed.
Require RetainedSelection.
Module R := RetainedSelection.
Definition record h tag := R.Desc (Nat.pred (N.to_nat (generation h))) (token tag) (token (RootHeader.parent h)).
Definition observation v := match v with Stop Vacant=>Some R.EmptySlot | Stop Damaged=>Some R.BadSlot
  | Stop Invalid=>None | Valid h rs tag=>Some (R.Good (record h tag)) end.
Definition retained a b := match observation a, observation b with Some p,Some q=>R.retain p q | _,_=>None end.
Theorem hard_refusal_no_fallback v : retained (Stop Invalid) v=None /\ retained v (Stop Invalid)=None.
Proof. destruct v as [[]|]; split; reflexivity. Qed.
Theorem damage_allows_intact_peer h rs tag : let r:=record h tag in
  retained (Stop Damaged) (Valid h rs tag)=Some [r] /\ retained (Valid h rs tag) (Stop Damaged)=Some [r].
Proof. split; reflexivity. Qed.
Theorem accepted_generation hash c hi p xs h rs tag : sized c -> length xs=4096 ->
  classify hash c hi p xs=Valid h rs tag -> R.gen (record h tag)=N.to_nat (generation h).
Proof. intros S L V. apply (sector_exact _ _ _ _ _ _ _ _ S L) in V as [[[[G _] _] _] _].
  unfold R.gen,record; cbn [R.index]. lia. Qed.

Corollary published_roundtrip hash c hi p h rs : sized c -> canonical hi p h rs ->
  length (hash (payload c h rs))=32 -> classify hash c hi p (serialize hash c h rs)=Valid h rs (hash (payload c h rs)).
Proof. intros S C Tag. apply sector_exact; [exact S| |tauto]. unfold serialize; rewrite app_length,Tag.
  destruct C as [H [T _]]. unfold payload; rewrite app_length,(header_length _ _ _ S H),(wire_length _ T); reflexivity. Qed.
Lemma empty_bytes xs : empty xs = true <-> Forall (eq x00) xs.
Proof. unfold empty; rewrite forallb_forall,Forall_forall; split; intros H x I;
  [apply Byte.byte_dec_bl|apply Byte.byte_dec_lb]; now apply H. Qed.
