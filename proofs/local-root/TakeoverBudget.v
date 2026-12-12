(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool Lia List.
(* All inputs are from one locked, verified member. The free-space scan
   supplies next; this calculation does not prove which bytes the OS read. *)
Definition overhead width first next := if first=?next then 0 else width.
Definition sub x y:=if y<=?x then Some(x-y) else None.
Definition budget width first next stop := if (first<=?next)&&(next<=?stop) then
 Some(next-first, sub (stop-next) (overhead width first next)) else None.
Lemma budget_ok width first next stop : first<=next<=stop -> budget width first next stop=
 Some(next-first,sub (stop-next) (overhead width first next)).
Proof. intro G;unfold budget;rewrite (proj2 (Nat.leb_le _ _) (proj1 G)),(proj2 (Nat.leb_le _ _) (proj2 G));reflexivity. Qed.
Lemma budget_invalid width first next stop : budget width first next stop=None <-> next<first \/ stop<next.
Proof. unfold budget;destruct(Nat.leb_spec first next), (Nat.leb_spec next stop);cbn;intuition (lia || discriminate). Qed.
Definition available width bytes := option_map (fun n=>n/width) bytes.
Definition fits frames (slots:option nat):= match slots with None=>false|Some n=>frames<=?n end.
Lemma fits_exact width first next stop frames : 0<width -> first<=next<=stop ->
 fits frames (available width (sub (stop-next) (overhead width first next)))=true <->
 next+overhead width first next+frames*width<=stop.
Proof. intros W G;unfold sub,available,fits;destruct(Nat.leb_spec (overhead width first next) (stop-next));cbn [option_map];
 [rewrite Nat.leb_le;split;[intro F;pose proof(Nat.mul_le_mono_r _ _ width F);pose proof(Nat.div_mod (stop-next-overhead width first next) width ltac:(lia));nia|intro B;apply Nat.div_le_lower_bound;nia]|intuition (nia || discriminate)]. Qed.
Definition need (frames:nat):=if frames=?0 then 1 else 2.
Definition generation max g frames:=if g+need frames<=?max then Some(S g) else None.
Lemma generation_exact max g frames h : generation max g frames=Some h <-> h=S g /\ h<=max /\ (frames<>0 -> S h<=max).
Proof. unfold generation,need;destruct(Nat.eqb_spec frames 0) as [->|N];[destruct(Nat.leb_spec (g+1) max)|destruct(Nat.leb_spec (g+2) max)];split;intro E;try discriminate;try (injection E as <-;intuition lia);destruct E as [-> [A B]];try reflexivity;try lia;specialize(B N);lia. Qed.

(* The model reserves generations but returns the FIRST generation for
   takeover. Reserving the mutation must not advance the stamp twice. *)
Definition checked max x n := if x+n<=?max then Some(x+n) else None.
Definition clock {A:Type} (add:A->A->option A) g required one :=
 match add g required with None=>None|Some _=>add g one end.
Lemma clock_exact max g frames : clock (checked max) g (need frames) 1=generation max g frames.
Proof. unfold clock,checked,generation;destruct(Nat.leb_spec (g+need frames) max);[|reflexivity].
 rewrite (proj2 (Nat.leb_le (g+1) max) ltac:(unfold need in *;destruct(frames=?0);lia));f_equal;lia. Qed.

(* First reject an invalid cursor. Pay for a replacement allocator only when
   the abandoned-write scan actually advanced that cursor. *)
Definition room width first next stop frames := match budget width first next stop with
 | Some (_,post) => fits frames (available width post) | None => false end.
Theorem room_exact width first next stop frames : 0<width -> room width first next stop frames=true <->
 first<=next<=stop /\ next + overhead width first next + frames*width<=stop.
Proof. intro W;unfold room;destruct (budget width first next stop) as [[a post]|] eqn:B.
 - assert (G:first<=next<=stop) by (destruct (Nat.le_gt_cases first next),(Nat.le_gt_cases next stop);try lia;
    exfalso;assert (budget width first next stop=None) by (apply budget_invalid;lia);congruence).
   rewrite (budget_ok _ _ _ _ G) in B;inversion B;subst. rewrite fits_exact by assumption;tauto.
 - apply budget_invalid in B;intuition (lia || discriminate). Qed.
(* Interpret one sequence both for the optional report and for writer admission.
   Failure to subtract the allocator cost is a valid report (no takeover room),
   not a zero-byte budget and not an invalid cursor. *)
Definition budget_program {V O B R:Type}
 (bind_prefix bind_free:O->(V->R)->R) (subtract:V->V->O) (eq:V->V->B) (choose:B->V->V->V)
 (report:V->O->R) (first next stop width zero:V) :=
 bind_prefix (subtract next first) (fun prefix=>bind_free (subtract stop next) (fun free=>
 report prefix (subtract free (choose (eq first next) zero width)))).
Lemma budget_program_exact w first next stop : budget_program
 (fun o k=>match o with Some v=>k v | None=>None end)
 (fun o k=>match o with Some v=>k v | None=>None end) sub Nat.eqb
 (fun b t f=>if b then t else f) (fun prefix post=>Some(prefix,post))
 first next stop w 0=budget w first next stop.
Proof. unfold budget_program,budget,overhead,sub;destruct(first<=?next),(next<=?stop);reflexivity. Qed.
Definition fits_program {O B V:Type} (test:O->(V->B)->B) (le:V->V->B) (div:V->V->V) post w frames :=
 test post (fun bytes=>le frames (div bytes w)).
Lemma fits_program_exact w post frames : fits_program (fun o k=>match o with Some v=>k v|None=>false end)
 Nat.leb Nat.div post w frames=fits frames (available w post).
Proof. destruct post;reflexivity. Qed.
(* An already-held writer has no takeover charge. The same whole-frame test
   applies to its remaining bytes; a partial frame cannot fund an append. *)
Theorem live_fits_exact w cursor stop frames : 0<w -> cursor<=stop ->
 fits frames (available w (Some (stop-cursor)))=true <-> cursor+frames*w<=stop.
Proof. intros W C;unfold available,fits;simpl;rewrite Nat.leb_le; split.
 - intro F. pose proof (Nat.mul_le_mono_r _ _ w F).
   pose proof (Nat.div_mod (stop-cursor) w ltac:(lia));nia.
 - intro B;apply Nat.div_le_lower_bound;nia.
Qed.
(* Reclaimed slots are already whole frames. Charge the append frontier only
   for demand they cannot meet; do not sum two capacities in machine words. *)
Definition append_demand {V:Type} (minus:V->V->V) (frames recycled:V) := minus frames recycled.
Theorem recycled_room_exact w bytes frames recycled :
 fits (append_demand Nat.sub frames recycled) (available w (Some bytes))=true <->
 frames <= recycled + bytes / w.
Proof. unfold fits,available,append_demand; cbn [option_map]; rewrite Nat.leb_le; lia. Qed.
From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Definition clock_program {V O:Type} (bind:O->O->O) (add:V->V->O) g required one := bind (add g required) (add g one).
Lemma clock_program_exact max g frames : clock_program (fun o r=>match o with Some _=>r|None=>None end)
 (checked max) g (need frames) 1=generation max g frames.
Proof. apply clock_exact. Qed.
Definition clock_code := clock_program (fun a b=>"{ "++a++"?; "++b++" }")
 (fun x n=>x++".checked_add("++n++")") "g" "if frames == 0 { 1 } else { 2 }" "1".
Definition bind_checked (name value:string) (cont:string->string) :=
 "let "++name++" = "++value++"?; "++cont name.
Definition budget_code := "{ "++budget_program (bind_checked "prefix") (bind_checked "free")
 (fun x y=>x++".checked_sub("++y++")") (fun x y=>x++" == "++y)
 (fun b t f=>"if "++b++" { "++t++" } else { "++f++" }")
 (fun prefix post=>"Some(AppendRecovery { abandoned_prefix_bytes: "++prefix++", post_takeover_append_bytes: "++post++" })")
 "first" "next" "end" "BLOCK" "0"++" }".
Definition room_code := fits_program (fun o k=>o++".is_some_and(|bytes| "++k "bytes"++")")
 (fun a b=>a++" <= "++b) (fun bytes w=>bytes++" / "++w) "remaining" "BLOCK" "frames".
Definition demand_code := append_demand (fun f r=>f++".saturating_sub("++r++")") "frames" "recycled".
Set Printing Width 1000.
Redirect "append-demand" Eval vm_compute in demand_code.
Redirect "takeover-generation" Eval vm_compute in clock_code.
Redirect "append-fits" Eval vm_compute in room_code.
Redirect "takeover-budget" Eval vm_compute in budget_code.

(* Units here are physical frame numbers, not bytes. A pure takeover may
   spend one unreachable prefix frame for the allocator. The graph walk is
   trusted to mark both retained roots; no old owner or open pins remain. *)
Local Open Scope nat_scope.
Definition rescue_slot reusable complete frames base first next stop (marked : nat -> bool) :=
  if reusable && complete && (frames =? 0) && (first <? next) && (next =? stop)
  then List.find (fun s => negb (marked s)) (List.seq base (first - base))
  else None.

Theorem rescue_slot_safe reusable complete frames base first next stop marked s :
  rescue_slot reusable complete frames base first next stop marked = Some s ->
  reusable = true /\ complete = true /\ frames = 0 /\ first < next /\ next = stop /\
  base <= s < first /\ marked s = false.
Proof.
  unfold rescue_slot. destruct (_ && _) eqn:E; [|discriminate].
  repeat rewrite Bool.andb_true_iff in E. destruct E as [[[[R C] F] L] T].
  apply Nat.eqb_eq in F; apply Nat.ltb_lt in L; apply Nat.eqb_eq in T.
  intro H. pose proof (List.find_some _ _ H) as [I M].
  apply List.in_seq in I. apply Bool.negb_true_iff in M. repeat split; auto; lia.
Qed.

Theorem rescue_slot_complete base first next marked : first < next ->
  rescue_slot true true 0 base first next next marked = None ->
  forall s, base <= s < first -> marked s = true.
Proof.
  intros L. unfold rescue_slot. rewrite (proj2 (Nat.ltb_lt _ _) L), (Nat.eqb_refl next). cbn.
  intros N s Bounds. assert (I : List.In s (List.seq base (first-base))) by (apply List.in_seq; lia).
  pose proof (List.find_none _ _ N s I) as M. now apply Bool.negb_false_iff in M.
Qed.

(* Replayable takeover uses the same range and mark test as reclaimable
   takeover. A complete mark is the union of both verified retained graphs
   under exclusive custody; seal ordering remains in RedoSeal. *)
Theorem rescue_preserves_both_graphs reusable complete frames base first next stop older tip s :
  rescue_slot reusable complete frames base first next stop
    (fun p => older p || tip p) = Some s ->
  base <= s < first /\ older s = false /\ tip s = false.
Proof.
  intro H. apply rescue_slot_safe in H. destruct H as (_ & _ & _ & _ & _ & B & M).
  apply Bool.orb_false_iff in M. tauto.
Qed.

(* When the mark came from a repairable cold selection, reservation may
   choose a dead slot, but no allocator write may precede the exact mirror
   reread. The caller has already confirmed its root pin under the lock. *)
Definition rescue_repair_ready pinned one_missing exact_repaired :=
  pinned && one_missing && exact_repaired.

Theorem rescue_with_repair_preserves_both_graphs pinned one_missing repaired
    base first next older tip s :
  rescue_repair_ready pinned one_missing repaired = true ->
  rescue_slot true true 0 base first next next (fun p => older p || tip p) = Some s ->
  pinned = true /\ one_missing = true /\ repaired = true /\
  base <= s < first /\ older s = false /\ tip s = false.
Proof.
  unfold rescue_repair_ready. repeat rewrite Bool.andb_true_iff.
  intros [[P M] E] S. apply rescue_preserves_both_graphs in S. tauto.
Qed.

(* Pack-bank rescue opts into the same local prefix overwrite only with an
   exact operator pin. The marked graph includes local edges in both roots
   and their snapshots, after verifying the external edges against sealed
   packs. The ordinary allocator-before-descriptors order is unchanged. *)
Definition takeover_reuse existing_reuse pack_bank pinned :=
  existing_reuse || (pack_bank && pinned).

Theorem pack_bank_rescue_preserves_local_edges pinned frames base first next stop older tip s :
  rescue_slot (takeover_reuse false true pinned) true frames base first next stop
    (fun p => older p || tip p) = Some s ->
  pinned = true /\ frames = 0 /\ first < next /\ next = stop /\
  base <= s < first /\ older s = false /\ tip s = false.
Proof.
  intro H. apply rescue_slot_safe in H. cbn in H.
  destruct H as (P & _ & F & L & T & B & M).
  apply Bool.orb_false_iff in M. tauto.
Qed.

Redirect "takeover-reuse" Eval vm_compute in "(existing_reuse || (pack_bank && pinned))".

Definition takeover_pack_repair pack_bank pinned one_missing :=
  pack_bank && pinned && one_missing.

Theorem pack_bank_repair_before_reuse pack_bank pinned one_missing exact_repaired
    base first next older tip s :
  takeover_pack_repair pack_bank pinned one_missing = true ->
  exact_repaired = true ->
  rescue_slot true true 0 base first next next (fun p => older p || tip p) = Some s ->
  pack_bank = true /\ pinned = true /\ one_missing = true /\ exact_repaired = true /\
  base <= s < first /\ older s = false /\ tip s = false.
Proof.
  unfold takeover_pack_repair. repeat rewrite Bool.andb_true_iff.
  intros [[B P] M] E S. apply rescue_preserves_both_graphs in S. tauto.
Qed.

Redirect "takeover-pack-repair" Eval vm_compute in "pack_bank && pinned && one_missing".
