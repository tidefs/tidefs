(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Install grants outlive per-lane executor slots. A publication turn needs
   every grant to have rejoined and every earlier dependent edit delivered.
   No read or dirty admission takes this exclusive grant. *)
Inductive Gate := Installing (n : nat) | Publishing.
Inductive Action := Place | Join | Checkpoint (earlier : nat) | Published | Read | Dirty.
Definition step (gate : Gate) (a : Action) : option Gate :=
  match gate, a with
  | Installing n, Place => Some (Installing (S n))
  | Installing (S n), Join => Some (Installing n)
  | Installing O, Checkpoint O => Some Publishing
  | Publishing, Published => Some (Installing O)
  | _, Read | _, Dirty => Some gate
  | _, _ => None
  end.
Theorem cut_needs_quiescence state earlier next :
  step state (Checkpoint earlier) = Some next ->
  state = Installing 0 /\ earlier = 0 /\ next = Publishing.
Proof. destruct state as [[|n]|], earlier; simpl; try discriminate. intros H. inversion H. auto. Qed.
Theorem no_interleaved_install : step Publishing Place = None.
Proof. reflexivity. Qed.
Theorem independent_progress state :
  step state Read = Some state /\ step state Dirty = Some state.
Proof. destruct state as [[|n]|]; split; reflexivity. Qed.
Definition outstanding_after_completion (remaining position : nat) :=
  if position <? remaining then Nat.pred remaining else remaining.
Theorem unrelated_completion_has_no_effect remaining position :
  remaining <= position -> outstanding_after_completion remaining position = remaining.
Proof. intros H. unfold outstanding_after_completion. apply Nat.ltb_ge in H. now rewrite H. Qed.
Theorem related_completion_reduces remaining position :
  position < remaining -> S (outstanding_after_completion remaining position) = remaining.
Proof. intros H. unfold outstanding_after_completion. rewrite (proj2 (Nat.ltb_lt _ _) H). lia. Qed.
Print Assumptions cut_needs_quiescence.
Print Assumptions related_completion_reduces.

(* One already sealed singleton may lend one placement, not publication,
   to a later funded overwrite. The install remains held after the first
   selector leaves. No successor contributes to that selector's evidence. *)
Module DisjointFollower.
Record cut := Cut { ticket : nat; root : nat; busy : bool; placed : nat }.
Definition issue c n disjoint funded :=
  if busy c && (placed c =? 0) && disjoint && funded && (0 <? n) && (n <=? 3)
  then Some (Cut (ticket c) (root c) true n) else None.
Definition exact c generation := root c + S (placed c) =? generation.
Definition leave c := Cut (ticket c) (root c) false (placed c).
Definition fresh c := negb (busy c) && (placed c =? 0).
Theorem no_second_turn c n d f c' : issue c n d f = Some c' ->
  busy c = true /\ d = true /\ f = true /\ placed c = 0 /\ ticket c' = ticket c /\
  root c' = root c /\ fresh (leave c') = false /\ exact c' (root c + S n) = true.
Proof.
  unfold issue. destruct (_ && _) eqn:E; [|discriminate].
  intro Q. inversion Q; subst. rewrite !andb_true_iff, Nat.eqb_eq, Nat.ltb_lt, Nat.leb_le in E.
  unfold fresh, leave, exact. cbn. rewrite Nat.eqb_refl. destruct n; [lia|]. cbn. tauto.
Qed.
Theorem exact_not_lower_bound c n : exact c n = true -> n = root c + S (placed c).
Proof. unfold exact. rewrite Nat.eqb_eq. auto. Qed.
Print Assumptions no_second_turn.
Print Assumptions exact_not_lower_bound.
End DisjointFollower.

(* The converse: a volume can buy one canonical turn across the sole
   pre-selector file WRITE. The weak reservation must have the same owner
   and incarnation throughout. Nobody can spend a dead grant as a new one. *)
Module PriorFile.
Record hold := Held { owner : nat; birth : nat; preparing : bool }.
Definition exact a b := (owner a =? owner b) && (birth a =? birth b)
                       && preparing a && preparing b.
Definition allow a peers independent singleton :=
  match peers with
  | (b :: nil)%list => exact a b && independent && singleton
  | _ => false
  end.
Theorem bind a peers i s : allow a peers i s = true ->
  peers = (a :: nil)%list /\ preparing a = true /\ i = true /\ s = true.
Proof.
  destruct peers as [|b [|c tl]]; try discriminate.
  destruct a as [o t p], b as [o' t' p']. unfold allow, exact. cbn.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[[ [ [H T] P] Q] I] S].
  subst. repeat split; reflexivity.
Qed.
Theorem same_handle_during_selection a first second :
  allow a first true true = true -> allow a second true true = true -> first = second.
Proof. intros H G. apply bind in H. apply bind in G. intuition congruence. Qed.
Print Assumptions bind.
Print Assumptions same_handle_during_selection.
End PriorFile.

(* The export-rebake predecessor remains singleton-only. An ordinary
   metadata cut can use a separate two-copy predecessor with obligatory
   handoff, never the named-volume inventory exception. Assume the Store
   authenticates both members, and binds them to the original digest. *)
Module FileRoster.
Inductive roster := Single | Mirror.
Inductive route := Ordinary | PairHandoff | Refuse.
Definition select (r : roster) (local quiet partial : bool) :=
  if local && quiet && negb partial then
    match r with Single => Ordinary | Mirror => PairHandoff end
  else Refuse.
Definition terminal (where_ : route) (live left right handoff : bool) :=
  match where_ with
  | Refuse => false
  | Ordinary => live && left
  | PairHandoff => live && left && right && handoff
  end.
Theorem mirror_needs_both local quiet partial live left right handoff :
  terminal (select Mirror local quiet partial) live left right handoff = true ->
  local = true /\ quiet = true /\ partial = false /\ live = true /\
  left = true /\ right = true /\ handoff = true.
Proof.
  unfold select. destruct (local && quiet && negb partial) eqn:E; try discriminate.
  unfold terminal. rewrite !andb_true_iff, negb_true_iff in E. rewrite !andb_true_iff. tauto.
Qed.
Theorem partial_refuses r local quiet : select r local quiet true = Refuse.
Proof. unfold select. now rewrite andb_false_r. Qed.
Print Assumptions mirror_needs_both.
Print Assumptions partial_refuses.
End FileRoster.

Module FullMemberCompletion.
(* A singleton selector may issue full sync rather than data-only. On a
   strict mirror, the last full sync covers the attached replacement, not
   just the selector. The stamps are live only until the cut returns. *)
Inductive phase := Prepared | DataChoice | FullChoice | BothAttached.
Definition covers (done : phase) (members : nat) :=
  match done with FullChoice => Nat.eqb members 1 | BothAttached => Nat.eqb members 2
                | _ => false end.
Definition exact (done : phase) (sealed live : list nat) (same_ticket quiet : bool) :=
  if list_eq_dec Nat.eq_dec live sealed
  then covers done (length sealed) && same_ticket && quiet else false.
Lemma rejoin done sealed live same_ticket quiet :
  exact done sealed live same_ticket quiet = true ->
  sealed = live /\ covers done (length sealed) = true /\ same_ticket = true /\ quiet = true.
Proof.
  unfold exact. destruct (list_eq_dec Nat.eq_dec live sealed); [|discriminate].
  rewrite !andb_true_iff. intuition congruence.
Qed.
Lemma no_late_append done sealed live same_ticket quiet :
  sealed <> live -> exact done sealed live same_ticket quiet = false.
Proof. unfold exact. destruct (list_eq_dec Nat.eq_dec live sealed); congruence. Qed.
Lemma data_only sealed live same_ticket quiet :
  exact DataChoice sealed live same_ticket quiet = false.
Proof. unfold exact. destruct (list_eq_dec Nat.eq_dec live sealed); reflexivity. Qed.
Print Assumptions rejoin.
Print Assumptions no_late_append.
Print Assumptions data_only.
End FullMemberCompletion.

Module ReclaimTail.
(* The publisher holds the owner from exact join through the table service
   and reply. Only the queue may select a successor in this interval. *)
Inductive duty := Fence | CheckWitness | NewBarrier.
Definition finish (pre joined final : nat) (authority sameRoot changedQueue : bool) :=
  if authority && sameRoot && Nat.eqb (S pre) joined then
    if Nat.eqb joined final then CheckWitness
    else if Nat.ltb joined final && changedQueue then NewBarrier else Fence
  else Fence.
Definition ack (d : duty) (verified fresh : bool) :=
  match d with Fence => false | CheckWitness => verified | NewBarrier => fresh end.
Lemma exact_entry p j f a r q v b :
  ack (finish p j f a r q) v b = true -> a = true /\ r = true /\ S p = j.
Proof.
  unfold finish. destruct (a && r && Nat.eqb (S p) j) eqn:E; [|discriminate].
  rewrite !andb_true_iff, Nat.eqb_eq in E. tauto.
Qed.
Lemma no_transfer p j f a r q v b :
  j <> f -> ack (finish p j f a r q) v b = true -> j < f /\ q = true /\ b = true.
Proof.
  intros H. unfold finish. destruct (a && r && Nat.eqb (S p) j); [|discriminate].
  apply Nat.eqb_neq in H. rewrite H. destruct (Nat.ltb j f && q) eqn:E; [|discriminate].
  rewrite andb_true_iff, Nat.ltb_lt in E. cbn. tauto.
Qed.
Lemma queue_progress p f v :
  S p < f -> ack (finish p (S p) f true true true) v true = true.
Proof.
  intros H. assert (D : S p <> f) by lia.
  apply Nat.ltb_lt in H. apply Nat.eqb_neq in D.
  unfold finish. rewrite Nat.eqb_refl, D, H. reflexivity.
Qed.
Print Assumptions exact_entry.
Print Assumptions no_transfer.
Print Assumptions queue_progress.
End ReclaimTail.

Module SiblingFile.
(* Identical logical inode numbers across different engines are ordinary.
   Compare the dataset identities; the lower certificate must still bind
   the same outstanding write and exclude its ranges and subject keys. *)
Record ready := { older : nat; root : nat; held : nat; prior : nat;
                  staged_only : bool; empty_buffers : bool; quiet : bool }.
Definition offer (r : ready) := negb (Nat.eqb (older r) (root r)) &&
  Nat.eqb (held r) (prior r) && staged_only r && empty_buffers r && quiet r.
Inductive answer := Wait | Fenced | Durable.
Definition admit (r : ready) (posted full : bool) :=
  if offer r && posted then if full then Durable else Fenced else Wait.
Lemma separates r p f : admit r p f = Durable ->
  older r <> root r /\ held r = prior r /\ staged_only r = true /\
  empty_buffers r = true /\ quiet r = true /\ p = true /\ f = true.
Proof.
  unfold admit. destruct (offer r && p) eqn:E; [destruct f|]; try discriminate.
  unfold offer in E. rewrite !andb_true_iff, negb_true_iff, Nat.eqb_neq, Nat.eqb_eq in E.
  intuition.
Qed.
Lemma no_fallback r f : admit r false f = Wait.
Proof. unfold admit. rewrite andb_false_r. reflexivity. Qed.
Lemma uncertain r : offer r = true -> admit r true false = Fenced.
Proof. intro H. unfold admit. rewrite H. reflexivity. Qed.
Print Assumptions separates.
Print Assumptions no_fallback.
Print Assumptions uncertain.
End SiblingFile.

Module TicketPolicy.
(* A submission can lose liveness at any boundary; the original ticket
   can only lose authority, never turn into a different kind of ticket. *)
Definition fallback (ordinary alive posted : bool) := ordinary && alive && negb posted.
Definition import_fenced (selected checked : bool) := selected && negb checked.
Lemma sibling_decline alive posted : fallback false alive posted = false.
Proof. reflexivity. Qed.
Lemma lost ordinary posted : fallback ordinary false posted = false.
Proof. destruct ordinary; reflexivity. Qed.
Lemma late_check : import_fenced true false = true.
Proof. reflexivity. Qed.
Print Assumptions sibling_decline.
Print Assumptions lost.
Print Assumptions late_check.
End TicketPolicy.

Module UnissuedPlan.
(* Only the typed successor can cross a clean decline. The physical price
   and any frontier supplied to the encoding closure do not cross it. *)
Inductive attempt := Refused | Sent | Failed.
Inductive result := Hold | Stop | Collect | Guarded (candidate credit : nat).
Definition decide a (live ordinary authority : bool) (root fresh : nat) :=
  match a with
  | Failed => Stop
  | Sent => Collect
  | Refused => if live && authority then
                 if ordinary then Guarded root fresh else Hold
               else Stop
  end.
Lemma only_unissued a l o ok x y r c : decide a l o ok x y = Guarded r c ->
  a = Refused /\ l = true /\ o = true /\ ok = true /\ r = x /\ c = y.
Proof. destruct a,l,o,ok; simpl; intros H; inversion H; auto 8. Qed.
Lemma no_second_issue l o ok x y : decide Sent l o ok x y = Collect.
Proof. reflexivity. Qed.
Lemma refusal_preserves_head x y : decide Refused true false true x y = Hold.
Proof. reflexivity. Qed.
Print Assumptions only_unissued.
Print Assumptions no_second_issue.
Print Assumptions refusal_preserves_head.
End UnissuedPlan.

(* Forced CREATE and metadata SETATTR demand the original root. A body
   drain can run between authorization and application. The namespace
   stamp includes the actual parent and permissions, not just its alias.
   No forced create exposes a handle before selection. *)
Module ForcedMetadata.
Inductive edit := Create | Attributes.
Inductive state := Authorized | Draining | Staged | Posted | Joined | Replied | Failed.
(* Recheck allocation, the supported operation and the live admission
   policy after paying for any intervening body, not at capture alone. *)
Inductive step (expected observed : nat) (eligible funded : bool) : state -> state -> Prop :=
| start : step expected observed eligible funded Authorized Draining
| apply_once : eligible = true -> funded = true -> expected = observed ->
     step expected observed eligible funded Draining Staged
| offer : step expected observed eligible funded Staged Posted
| checked : step expected observed eligible funded Posted Joined
| guarded_checked : step expected observed eligible funded Staged Joined
| finish : step expected observed eligible funded Joined Replied
| fail s : s <> Replied -> s <> Failed -> step expected observed eligible funded s Failed.
Definition visible k s := match k,s with
| Create,Replied => true | Attributes,Replied => true | _,_ => false end.
Definition revision s := match s with
| Authorized => 0 | Draining => 1 | Staged => 2 | Posted => 3
| Joined => 4 | Replied => 5 | Failed => 6 end.
Theorem no_stale_mutation a b e f s : step a b e f s Staged -> a = b /\ e = true /\ f = true.
Proof. intro H. inversion H; auto. Qed.
Theorem no_reapply a b e f s t : step a b e f s t -> revision s < revision t.
Proof. intro H. inversion H; subst; simpl; try lia.
  destruct s; simpl in *; try contradiction; lia.
Qed.
Theorem after_verification a b e f k s t : step a b e f s t -> visible k t = true -> s = Joined.
Proof. intros H. inversion H; subst; destruct k; simpl; congruence. Qed.
Theorem loss_after_offer a b e f t : step a b e f Posted t -> t = Joined \/ t = Failed.
Proof. intros H. inversion H; subst; auto. Qed.
Print Assumptions no_stale_mutation.
Print Assumptions no_reapply.
Print Assumptions after_verification.
Print Assumptions loss_after_offer.
End ForcedMetadata.

(* On the local only-dataset route an empty regular create can purchase
   one group. An ordinary explicit time edit can only follow the birth
   it names. Identities here are incarnations, not path or slot numbers.
   Paid is the live, unspent grant, not proof of actual fit at selection. *)
Module OpenMetadata.
Inductive request := Birth (file : nat) | Times (file : nat).
Record group := G { born : list nat; ops : nat; paid : bool; chosen : nat }.
Definition live r g := match r with
| Birth i => negb (existsb (Nat.eqb i) (born g))
| Times i => existsb (Nat.eqb i) (born g)
end.
Definition apply_edit r g :=
  G (match r with Birth i => i :: born g | Times _ => born g end)
    (S (ops g)) true (chosen g).
Definition accept (bound : nat) (ordinary exact room : bool) r g :=
  if ordinary && exact && room && paid g && (S (ops g) <? bound) && live r g
  then Some (apply_edit r g) else None.
Theorem charged_and_bounded n a e f r g g' : accept n a e f r g = Some g' ->
  a = true /\ e = true /\ f = true /\ paid g = true /\ paid g' = true /\
  ops g' < n /\ chosen g' = chosen g /\ incl (born g) (born g').
Proof.
  unfold accept. destruct (_ && live r g) eqn:B; try discriminate.
  repeat rewrite andb_true_iff in B. rewrite Nat.ltb_lt in B.
  intros H; inversion H; subst. destruct r; simpl in *; intuition.
  all: unfold incl in *; simpl; auto.
Qed.
Theorem no_old_stamp n a e f i g g' : accept n a e f (Times i) g = Some g' -> In i (born g).
Proof.
  unfold accept. destruct (_ && live (Times i) g) eqn:B; try discriminate.
  apply andb_true_iff in B as [_ B]. simpl in B.
  apply existsb_exists in B as [j [H E]]. apply Nat.eqb_eq in E. subst; auto.
Qed.
Inductive completion := Refuse | Verified (root : nat) | Unknown.
Definition settle g c := match c with
| Refuse => Some g
| Verified root => Some (G [] 0 false root)
| Unknown => None
end.
Theorem unpaid_only_after_selection g c g' : paid g = true -> settle g c = Some g' ->
  paid g' = false -> c = Verified (chosen g').
Proof. destruct c; simpl; intros A B C; inversion B; subst; [congruence|reflexivity]. Qed.
Theorem no_rebate_to_peer prior other root allowance actual limit :
  prior = other + root + allowance -> prior <= limit ->
  actual <= root + allowance -> other + actual <= limit /\
  prior - (allowance + root) = other.
Proof. intros; lia. Qed.
Print Assumptions charged_and_bounded.
Print Assumptions no_old_stamp.
Print Assumptions unpaid_only_after_selection.
Print Assumptions no_rebate_to_peer.
End OpenMetadata.

Module CreatePressure.
(* One opportunity per selected generation. The notice holds no grant,
   request, or publisher. Recheck a clean owner, file checkpoint pressure
   (not a zero price) and current publication custody on the manager. *)
Inductive notice := Quiet | Offered (g : nat) | Spent (g : nat).
Definition fresh (n : notice) (g : nat) :=
  match n with Quiet => true | Offered k | Spent k => negb (k =? g) end.
Definition offer n g clean pressure watch :=
  if fresh n g && clean && pressure && watch then Some (Offered g) else None.
Definition service n (g : nat) clean pressure turn :=
  match n with
  | Offered k => (k =? g) && clean && pressure && turn
  | _ => false
  end.
Lemma exact_service n g c f t : service n g c f t = true ->
  n = Offered g /\ c = true /\ f = true /\ t = true.
Proof.
  destruct n; cbn; try discriminate.
  rewrite !andb_true_iff, Nat.eqb_eq. intros [[[E C] F] T]. subst; auto.
Qed.
Lemma no_renewal n g c f w n' : offer n g c f w = Some n' ->
  forall a b d, offer n' g a b d = None.
Proof.
  unfold offer. destruct (_ && w); try discriminate.
  intros E a b d. inversion E; subst. cbn. rewrite Nat.eqb_refl. reflexivity.
Qed.
Lemma attempt_spent g c f t :
  offer (Spent g) g c f t = None /\ service (Spent g) g c f t = false.
Proof. unfold offer. cbn. rewrite Nat.eqb_refl. auto. Qed.
(* A retry spends only actual post-service credit, never the number of
   nominated bytes. The parent and owner checks are not cached either. *)
Definition retry (owner parent : bool) (price available : nat) :=
  owner && parent && (price <=? available).
Lemma no_speculative_admission a p cost credit : retry a p cost credit = true ->
  a = true /\ p = true /\ cost <= credit.
Proof. unfold retry. rewrite !andb_true_iff, Nat.leb_le. tauto. Qed.
(* The Pool preference may expire or be deferred. Only the manager can
   consume the wake, under the owner and selector; shutdown disarms it.
   The request deadline is refusal, not permission to edit. *)
Inductive edge := Off | Consumed | Deferred | Notified.
Definition pending w := match w with Deferred | Notified => true | _ => false end.
Inductive reply := Reject | Park | Reprice.
Definition poll n (g : nat) live w (expired : bool) :=
  if expired then Reject else
  match n with
  | Offered k => if (k =? g) && live && pending w then Park else Reprice
  | _ => Reprice
  end.
Lemma no_early_edit g w expired : pending w = true ->
  poll (Offered g) g true w expired <> Reprice.
Proof. unfold poll. intros E. rewrite Nat.eqb_refl, E. destruct expired; discriminate. Qed.
Lemma bounded_park n g a w : poll n g a w true = Reject.
Proof. reflexivity. Qed.
Lemma stop_releases_offer n g a w : pending w = false -> poll n g a w false = Reprice.
Proof. unfold poll. intros E. destruct n; try reflexivity. rewrite E, andb_false_r. reflexivity. Qed.
(* Demand can survive a read loan. A wake is not a reuse decision. *)
Definition demand (ordinary file : bool) := ordinary || file.
Definition runnable n g clean ordinary file exclusive :=
  service n g clean (demand ordinary file) exclusive && file.
Lemma pin_cannot_erase_demand file : demand true file = true.
Proof. reflexivity. Qed.
Lemma no_loan_bypass n g c a t : runnable n g c a false t = false.
Proof. unfold runnable. apply andb_false_r. Qed.
Lemma released_loan g a : runnable (Offered g) g true a true true = true.
Proof. unfold runnable, service, demand. rewrite Nat.eqb_refl, orb_true_r. reflexivity. Qed.
(* The cursor denotes a prefix of the current ordered queue, not proof
   that keys in it are dead or already processed. Only the nomination
   changes. Filter the entire result through the same eligibility test. *)
Definition nominate (keys : list nat) (cursor limit : nat) (create : bool) :=
  firstn limit (if create && (length keys <=? limit) then keys else skipn cursor keys).
Lemma current_batch keys cursor limit eligible : length keys <= limit ->
  filter eligible (nominate keys cursor limit true) = filter eligible keys.
Proof.
  intro H. unfold nominate. rewrite (proj2 (Nat.leb_le _ _) H). cbn.
  rewrite firstn_all2; auto.
Qed.
Lemma rotate_large keys cursor limit : limit < length keys ->
  nominate keys cursor limit true = nominate keys cursor limit false.
Proof. intro H. unfold nominate. rewrite (proj2 (Nat.leb_gt _ _) H). reflexivity. Qed.
Lemma bounded_batch keys cursor limit create :
  length (nominate keys cursor limit create) <= limit.
Proof. unfold nominate. rewrite firstn_length. apply Nat.le_min_l. Qed.
Print Assumptions current_batch.
Print Assumptions rotate_large.
Print Assumptions bounded_batch.

(* Model the lexicographic pair (entries, queue turn owed) without
   requiring an extra counter or arithmetic on the real queue length. *)
Definition rank (entries : nat) (owed : bool) := 2 * entries + if owed then 1 else 0.
Lemma smaller_queue_or_finished_turn b a w v : rank a v < rank b w <->
  a < b \/ (a = b /\ w = true /\ v = false).
Proof. unfold rank. destruct w, v; intuition (try discriminate; lia). Qed.
Lemma queue_cannot_repeat b a w : rank a w < rank b false -> a < b.
Proof. rewrite smaller_queue_or_finished_turn. intuition discriminate. Qed.
Print Assumptions smaller_queue_or_finished_turn.
Print Assumptions queue_cannot_repeat.

(* Carry only the remaining handoffs, never fresh admission or custody.
   before and after encode rank. The budget counts handoffs, not bytes.
   g is the generation after service, read before releasing the owner.
   stop includes an eligibility failure, loss or credit above low water. *)
Definition after_service (g before after remaining : nat) (low eligible : bool) :=
  match remaining with
  | S k => if (after <? before) && low && eligible
           then (Offered g, k) else (Spent g, 0)
  | O => (Spent g, 0)
  end.
Lemma strict_continuation g b a r l e h k :
  after_service g b a r l e = (Offered h, k) ->
  h = g /\ a < b /\ S k = r /\ l = true /\ e = true.
Proof.
  destruct r; unfold after_service; try discriminate.
  destruct ((a <? b) && l && e) eqn:B; try discriminate.
  rewrite !andb_true_iff, Nat.ltb_lt in B. intros H. inversion H; subst.
  repeat split; tauto.
Qed.
Lemma exhausted_stops g b a l e : after_service g b a 0 l e = (Spent g, 0).
Proof. reflexivity. Qed.
Lemma stalled_stops g b a r l e : b <= a -> after_service g b a r l e = (Spent g, 0).
Proof. intros H. destruct r; unfold after_service; auto. apply Nat.ltb_ge in H. rewrite H. reflexivity. Qed.
Lemma still_parked g b a r l e h k w expired :
  after_service g b a r l e = (Offered h, k) -> pending w = true ->
  poll (Offered h) g true w expired <> Reprice.
Proof.
  intros H. apply strict_continuation in H as [E _]. subst h. apply no_early_edit.
Qed.
Print Assumptions strict_continuation.
Print Assumptions exhausted_stops.
Print Assumptions stalled_stops.
Print Assumptions still_parked.
Print Assumptions pin_cannot_erase_demand.
Print Assumptions no_loan_bypass.
Print Assumptions released_loan.
Print Assumptions no_early_edit.
Print Assumptions bounded_park.
Print Assumptions stop_releases_offer.
Print Assumptions exact_service.
Print Assumptions no_renewal.
Print Assumptions attempt_spent.
Print Assumptions no_speculative_admission.
End CreatePressure.

Module SameRoot.
(* Exactly two priced overwrites, in admission order. A younger physical
   grant is still outstanding. The old map for that inode remains selected;
   the allocator and the high-water mark have already advanced. *)
Record edit := { file : nat; version : nat; old : nat; charge : nat }.
Record pair := { first : edit; held : edit; base : nat; high : nat;
                 complete : bool; grant : bool; separate : bool }.
Definition offer p :=
  negb (Nat.eqb (file (first p)) (file (held p))) &&
  Nat.eqb (version (first p)) (S (base p)) &&
  Nat.eqb (version (held p)) (S (version (first p))) &&
  complete p && grant p && separate p.
Definition visible b a (i : nat) :=
  if Nat.eqb i (file b) then version b else if Nat.eqb i (file a) then version a else 0.
Definition before e := {| file := file e; version := old e; old := old e; charge := 0 |}.
Definition projected p := visible (first p) (before (held p)).
Definition live p := visible (first p) (held p).
Inductive decision := Wait | Stop | AckFirst.
Definition settle p posted (verified : bool) :=
  if offer p && posted then if verified then AckFirst else Stop else Wait.
Lemma cut p posted verified : settle p posted verified = AckFirst ->
  projected p (file (first p)) = version (first p) /\
  projected p (file (held p)) = old (held p) /\
  live p (file (held p)) = version (held p) /\
  version (held p) = S (S (base p)) /\ separate p = true /\ grant p = true /\
  complete p = true /\ posted = true /\ verified = true.
Proof.
  unfold settle, offer. destruct (_ && posted) eqn:E; [destruct verified|]; try discriminate.
  rewrite !andb_true_iff, negb_true_iff, !Nat.eqb_eq in E.
  unfold projected, live, visible, before. cbn. rewrite !Nat.eqb_refl.
  rewrite (Nat.eqb_sym (file (held p)) (file (first p))).
  assert (D : Nat.eqb (file (first p)) (file (held p)) = false) by tauto.
  rewrite D. intuition congruence.
Qed.
Lemma restore_or_fence p posted : settle p posted false <> AckFirst /\
  (offer p = true -> posted = true -> settle p posted false = Stop).
Proof. unfold settle. destruct (offer p), posted; cbn; intuition discriminate. Qed.
(* Joining B must not retire A's permit, signal its waiter, or resurrect
   allocator identifiers consumed by either edit when later undoing A. *)
Definition notify (selected waiting : nat) := Nat.eqb waiting selected.
Definition rollback p := (projected p, high p).
Lemma rebase p g :
  notify g (S g) = false /\ notify (S g) (S g) = true /\
  charge (first p) + charge (held p) - charge (first p) = charge (held p) /\
  fst (rollback p) (file (first p)) = version (first p) /\ snd (rollback p) = high p.
Proof.
  unfold notify, rollback, projected, visible. cbn. rewrite !Nat.eqb_refl.
  assert (D : Nat.eqb (S g) g = false) by (apply Nat.eqb_neq; lia).
  split; [exact D|]. intuition lia.
Qed.
Print Assumptions cut.
Print Assumptions restore_or_fence.
Print Assumptions rebase.
End SameRoot.

Module OpenNotification.
(* On recovery, the first open group and the recovered watermark may
   coincide. Numeric equality alone neither signals nor moves a waiter. *)
Definition move (watermark old current next : nat) (delivered : bool) :=
  (watermark <=? old) && (old =? current) && (S old =? next) && negb delivered.
Lemma open_only w g i j b : move w g i j b = true ->
  w <= g /\ i = g /\ j = S g /\ b = false.
Proof. unfold move. rewrite !andb_true_iff, Nat.leb_le, !Nat.eqb_eq, negb_true_iff. intuition. Qed.
Lemma recovered g : move g g g (S g) false = true /\ move g g g (S g) true = false.
Proof. unfold move. rewrite Nat.leb_refl, !Nat.eqb_refl. auto. Qed.
Print Assumptions open_only.
Print Assumptions recovered.
End OpenNotification.

(* One imported Pool owns a single slot. The ticket captures the actual
   predecessor, grant and owner, not a client request number. Semantic
   freshness and verified member completion are independent obligations. *)
Module PoolPublisher.
Inductive Work := File | Volume | Maintenance.
Inductive State := Open (gen : nat) | Held (gen : nat) (w : Work) (ticket : nat) | Reopen.
Definition issue s w t (transferred : bool) :=
  match s with
  | Open g => if transferred then Held g w t else Open g
  | _ => s
  end.
Definition join s t (fresh terminal exact : bool) :=
  match s with
  | Held g w original =>
    if (t =? original) && fresh then
      if terminal then
        if exact then match w with Maintenance => Open g | _ => Open (S g) end
        else Reopen
      else s
    else Reopen
  | _ => s
  end.
Theorem decline g w t : issue (Open g) w t false = Open g.
Proof. reflexivity. Qed.
Theorem no_second_owner g w t other k sent :
  issue (Held g w t) other k sent = Held g w t.
Proof. reflexivity. Qed.
Theorem pending_retains_original g w t exact :
  join (Held g w t) t true false exact = Held g w t.
Proof. cbn. now rewrite Nat.eqb_refl. Qed.
Theorem only_the_original_can_publish g w k t fresh terminal exact :
  join (Held g w k) t fresh terminal exact = Open (S g) ->
  t = k /\ fresh = true /\ terminal = true /\ exact = true /\ w <> Maintenance.
Proof.
  unfold join. destruct (t =? k) eqn:E; [apply Nat.eqb_eq in E | discriminate].
  destruct fresh, terminal, exact; cbn; try discriminate.
  intro H. assert (Hkind : w <> Maintenance).
  { intros ->. injection H. lia. }
  repeat split; assumption.
Qed.
Theorem uncertain_is_terminal g w k t fresh other n :
  issue (join (Held g w k) t fresh true false) other n true = Reopen.
Proof. unfold join. destruct (_ && _); reflexivity. Qed.
Print Assumptions only_the_original_can_publish.
Print Assumptions uncertain_is_terminal.
End PoolPublisher.

Module CandidateCustody.
Inductive stage := Proposed (candidate : nat) | InFlight (candidate : nat)
                 | Installed (candidate : nat) | Lost.
Definition issue candidate (accepted : bool) :=
  if accepted then InFlight candidate else Proposed candidate.
Definition settle (s : stage) (verified : bool) :=
  match s with InFlight candidate => if verified then Installed candidate else Lost
             | _ => Lost end.
Theorem no_second_candidate a b accepted verified :
  settle (issue a accepted) verified = Installed b -> a = b /\ accepted = true /\ verified = true.
Proof. destruct accepted, verified; simpl; intros H; inversion H; auto. Qed.
Theorem no_second_settlement a accepted verified again :
  settle (settle (issue a accepted) verified) again = Lost.
Proof. destruct accepted, verified; reflexivity. Qed.
Print Assumptions no_second_candidate.
Print Assumptions no_second_settlement.
End CandidateCustody.

Module PublishedDependency.
Inductive phase := Unselected | Owed | Ready | Fenced.
Definition accept (verified derivative : bool) :=
  if verified then if derivative then Owed else Ready else Fenced.
Definition finish (p : phase) (verified : bool) :=
  match p with Owed => if verified then Ready else Fenced | _ => Fenced end.
Theorem selected_not_terminal v : accept v true <> Ready.
Proof. destruct v; discriminate. Qed.
Theorem derivative_requires_both a b :
  finish (accept a true) b = Ready -> a = true /\ b = true.
Proof. destruct a,b; simpl; try discriminate; auto. Qed.
Print Assumptions derivative_requires_both.
End PublishedDependency.

(* A selected canonical root does not give its derivative's reservation
   to another writer. The key denotes the original import and successor
   generation; the physical flight separately checks both exact replies. *)
Module DerivativePublisher.
Inductive state := RootSelecting (key : nat) | TailOwed (key : nat)
                 | TailPosted (key : nat) | Installed | Fenced.
Inductive completion := Waiting | Exact | Failed.
Definition admits_successor s := match s with RootSelecting _ => true | _ => false end.
Definition adopt s := match s with RootSelecting k => TailOwed k | _ => Fenced end.
Definition post s presented :=
  match s with TailOwed k => if k =? presented then TailPosted k else Fenced | _ => Fenced end.
Definition join s presented reply :=
  match s with
  | TailPosted k => if k =? presented then
      match reply with Waiting => s | Exact => Installed | Failed => Fenced end
    else Fenced
  | _ => Fenced
  end.
Definition abort (_ : state) := Fenced.
Theorem cannot_admit_during_derivative k presented exact :
  admits_successor (adopt (RootSelecting k)) = false /\
  admits_successor (post (TailOwed k) presented) = false /\
  admits_successor (join (TailPosted k) presented exact) = false.
Proof. cbn. destruct (k =? presented), exact; auto. Qed.
Theorem only_exact_terminal_releases k presented reply :
  join (TailPosted k) presented reply = Installed -> k = presented /\ reply = Exact.
Proof.
  cbn. destruct (k =? presented) eqn:E, reply; try discriminate.
  intros _. apply Nat.eqb_eq in E. auto.
Qed.
Theorem failed_terminal_fences k : join (TailPosted k) k Failed = Fenced.
Proof. cbn. now rewrite Nat.eqb_refl. Qed.
Theorem aborted_cannot_post_or_finish s k exact :
  post (abort s) k = Fenced /\ join (abort s) k exact = Fenced.
Proof. split; reflexivity. Qed.
Print Assumptions only_exact_terminal_releases.
End DerivativePublisher.

Module CutAdmission.
Inductive prior := NoneHeld | Independent | Conflict.
Inductive permission := Wait | Standard | Certified.
Definition choose (held : prior) (exact_required : bool) :=
  match held with
  | NoneHeld => if exact_required then Wait else Standard
  | Independent => Certified
  | Conflict => Wait
  end.
Theorem no_fallback p : choose p true <> Standard.
Proof. destruct p; discriminate. Qed.
Theorem requires_certificate p b : choose p b = Certified -> p = Independent.
Proof. destruct p,b; simpl; congruence. Qed.
Print Assumptions no_fallback.
Print Assumptions requires_certificate.
End CutAdmission.

(* A ready projection can hold a physically ordinary turn. The right to
   prepare an independent member is not the right to widen a root. *)
Module Projection.
Definition guarded (prior projected : bool) := negb (orb prior projected).
Theorem no_widen prior : guarded prior true = false.
Proof. now destruct prior. Qed.
Theorem full_only prior projected : guarded prior projected = true ->
  prior = false /\ projected = false.
Proof. destruct prior, projected; simpl; try discriminate; auto. Qed.
Print Assumptions no_widen.
Print Assumptions full_only.
End Projection.

Module RosterAdmission.
(* Opening consumes the verified, shared-locked file with the roster.
   There is no file parameter on registration or re-entry. *)
Inductive phase := Unhosted | Opened (record : nat) | Connecting | Registered | Fenced.
Definition take (p : phase) : option nat * phase :=
  match p with Opened record => (Some record, Connecting) | _ => (None, p) end.
Theorem exact_claim p record next : take p = (Some record, next) -> p = Opened record.
Proof. destruct p; simpl; try discriminate. intros H. now inversion H. Qed.
Theorem once p : fst (take (snd (take p))) = None.
Proof. now destruct p. Qed.
Print Assumptions exact_claim.
Print Assumptions once.
End RosterAdmission.

Module CarrierDrain.
From Stdlib Require Import Bool.
Definition acquire paused idle installers forced :=
  paused && idle && negb installers && negb forced.
Definition retire held joined durable := held && joined && durable.
Theorem pause_only p i : acquire p false i false = false.
Proof. unfold acquire. now rewrite andb_false_r. Qed.
Theorem retain held joined : retire held joined false = false.
Proof. unfold retire. now rewrite andb_false_r. Qed.
Theorem no_admission j d : retire false j d = false.
Proof. reflexivity. Qed.
Print Assumptions pause_only.
Print Assumptions retain.
Print Assumptions no_admission.
End CarrierDrain.

Module AttachmentClosure.
From Stdlib Require Import Bool.
Inductive phase := Running | Joined | Quarantined | Retired.
Definition depart (old : phase) (joined ticket idle held terminal : bool) :=
  match old with
  | Retired => Retired
  | Quarantined => Quarantined
  | _ => if negb joined then old else if terminal then Quarantined else
           if negb ticket && idle && held then Retired else Joined
  end.
Theorem refused idle : depart Joined true false idle false false = Joined.
Proof. now destruct idle. Qed.
Theorem between_bodies idle held : depart Joined true true idle held false = Joined.
Proof. reflexivity. Qed.
Theorem sticky j t i h f : depart Quarantined j t i h f = Quarantined.
Proof. reflexivity. Qed.
Theorem retry : depart (depart Running true false false false false)
    true false true true false = Retired.
Proof. reflexivity. Qed.
Print Assumptions refused.
Print Assumptions between_bodies.
Print Assumptions sticky.
Print Assumptions retry.
End AttachmentClosure.

(* The closure is ready before deciding to place a private prefix. The
   protected executor can check existing records, but a completion is not
   authority to choose a new root. Each token denotes the full tuple of
   member, payload birth and bytes, receipt birth and bytes. The two
   members of a mirror are distinct consecutive obligations. *)
Module ClosureEvidence.
Inductive route := Whole | PlaceOnly | Park.
Definition choose (turn fits spare : bool) :=
  if turn then Whole else if fits && spare then PlaceOnly else Park.
Theorem no_extra_install t f s : choose t f s = PlaceOnly ->
  t = false /\ f = true /\ s = true.
Proof. destruct t, f, s; simpl; intuition discriminate. Qed.

Record cut := Cut { ticket : nat; port : nat; unpaid : list nat }.
Definition confirm c stamp serial seen :=
  match unpaid c with
  | [] => None
  | x :: rest =>
    if (ticket c =? stamp) && (port c =? serial) && (x =? seen)
    then Some (Cut stamp (S serial) rest) else None
  end.
Fixpoint consume c stamp serial replies :=
  match replies with
  | [] => Some c
  | x :: rest => match confirm c stamp serial x with
    | Some c' => consume c' stamp (S serial) rest
    | None => None end
  end.
Theorem exact_prefix replies serial stamp todo after :
  consume (Cut stamp serial todo) stamp serial replies = Some after ->
  todo = replies ++ unpaid after /\ ticket after = stamp /\
  port after = serial + length replies.
Proof.
  revert serial todo after. induction replies as [|r rs IH]; intros serial todo after H.
  - simpl in H. inversion H. simpl. auto with arith.
  - destruct todo as [|x xs]; cbn [consume confirm unpaid ticket port] in H; try discriminate.
    rewrite !Nat.eqb_refl in H. simpl in H.
    destruct (x =? r) eqn:E; try discriminate.
    apply Nat.eqb_eq in E. subst x. apply IH in H.
    destruct H as [T [K P]]. simpl. rewrite T. split; [reflexivity|]. split; [exact K|lia].
Qed.
Theorem no_missing_mate stamp p expected responses final :
  consume (Cut stamp p expected) stamp p responses = Some final ->
  unpaid final = [] -> responses = expected.
Proof.
  intros H E. apply exact_prefix in H. destruct H as [H _].
  rewrite E, app_nil_r in H. symmetry. exact H.
Qed.
Theorem no_foreign_turn c s p token next : confirm c s p token = Some next ->
  ticket c = s /\ port c = p /\ unpaid c = token :: unpaid next.
Proof.
  destruct c as [t q [|x xs]]; cbn [confirm unpaid ticket port]; try discriminate.
  destruct ((t =? s) && (q =? p) && (x =? token)) eqn:E; try discriminate.
  intros H. inversion H. repeat rewrite andb_true_iff in E.
  repeat rewrite Nat.eqb_eq in E. simpl. destruct E as [[-> ->] ->]. auto.
Qed.
Print Assumptions no_extra_install.
Print Assumptions no_missing_mate.
Print Assumptions no_foreign_turn.
End ClosureEvidence.

(* A dependency walk never changes the selected index. Readers can use
   the settled cut while mutation is excluded, not while a selector is
   changing it. Fencing wins over both permissions. *)
Module ObservationDuty.
Inductive duty := Idle | Observe | Mutate | Fenced.
Definition settled d := match d with Idle | Observe => true | _ => false end.
Definition may_start d := match d with Idle => true | _ => false end.
Definition release d := match d with Observe => Idle | _ => Fenced end.
Theorem observe_only d : settled d = true /\ may_start d = false <-> d = Observe.
Proof. destruct d; simpl; intuition discriminate. Qed.
Theorem no_foreign_release d : release d = Idle -> d = Observe.
Proof. destruct d; simpl; intuition discriminate. Qed.
Print Assumptions observe_only.
Print Assumptions no_foreign_release.
End ObservationDuty.

(* Promotion consumes a guarded dispatch under uninterrupted exclusion.
   No read of an advisory busy flag confers either capability. *)
Module EditTurn.
Inductive state := Idle | Guard (owner port : nat) | Publishing (owner port : nat).
Definition promote s owner (live : bool) :=
  match s with
  | Guard stamp offer => if live && Nat.eqb stamp owner then Some (Publishing stamp offer) else None
  | _ => None
  end.
Theorem exact_conversion s o h t : promote s o h = Some t ->
  h = true /\ exists p, s = Guard o p /\ t = Publishing o p.
Proof.
  destruct s as [|i p|i p]; simpl; try discriminate.
  destruct (h && (i =? o)) eqn:E; try discriminate.
  apply andb_true_iff in E. destruct E as [-> E]. apply Nat.eqb_eq in E.
  intros H. inversion H. subst. split; [reflexivity|]. exists p. auto.
Qed.
Theorem no_second_conversion s o h t o' h' : promote s o h = Some t -> promote t o' h' = None.
Proof. intros H. destruct (exact_conversion s o h t H) as [_ [p [_ ->]]]. reflexivity. Qed.
End EditTurn.

(* The publisher and a detached continuation can both close admission.
   A maintenance observation of either failure has no shutdown authority.
   Teardown still has to reconcile custody; it cannot clear the bit. *)
Module ImportFence.
Inductive event := Decline | Joined | Uncertain | LostCompletion | Tick.
Inductive duty := Service | ReportOnly | Teardown.
Definition advance (closed : bool) (e : event) : bool :=
  match e with Uncertain | LostCompletion => true | _ => closed end.
Definition manager (closed stop : bool) :=
  if stop then Teardown else if closed then ReportOnly else Service.
Definition settle closed (history : list event) := fold_left advance history closed.

Lemma sticky history : settle true history = true.
Proof.
  unfold settle. induction history as [|e es IH]; [reflexivity|].
  simpl. destruct e; exact IH.
Qed.
Theorem failure_disables_work_not_control before e after :
  e = Uncertain \/ e = LostCompletion ->
  manager (settle false (before ++ e :: after)) false = ReportOnly.
Proof.
  intros [-> | ->]; unfold settle; rewrite fold_left_app; simpl;
    change (manager (settle true after) false = ReportOnly);
    rewrite sticky; reflexivity.
Qed.
Theorem refusal_is_not_a_fence :
  manager (settle false [Decline; Tick; Joined]) false = Service.
Proof. reflexivity. Qed.
Theorem only_stop closed stop : manager closed stop = Teardown <-> stop = true.
Proof. destruct closed, stop; simpl; split; congruence. Qed.
Definition disk closed transport lease := manager closed (negb (transport && lease)).
Theorem disk_retains_authority_until_loss closed transport lease :
  disk closed transport lease = Teardown <-> transport = false \/ lease = false.
Proof.
  unfold disk. rewrite only_stop.
  destruct transport, lease; simpl; intuition congruence.
Qed.

(* An errno is terminal only after exact sequence, operation and wire
   checks. A successful answer with a bad local witness is not this case. *)
Definition failed_barrier (exact reported current : bool) :=
  (advance false Uncertain, exact && reported && current).
Theorem failed_barrier_no_admission exact reported current :
  fst (failed_barrier exact reported current) = true.
Proof. reflexivity. Qed.
Theorem retained_transport_requires_receipt exact reported current :
  snd (failed_barrier exact reported current) = true <->
  exact = true /\ reported = true /\ current = true.
Proof. simpl. rewrite !andb_true_iff. tauto. Qed.
End ImportFence.

Print Assumptions ImportFence.failure_disables_work_not_control.
Print Assumptions ImportFence.refusal_is_not_a_fence.
Print Assumptions ImportFence.only_stop.
Print Assumptions ImportFence.disk_retains_authority_until_loss.
Print Assumptions ImportFence.failed_barrier_no_admission.
Print Assumptions ImportFence.retained_transport_requires_receipt.

(* An import remembers what it decoded, not its append position. Model
   the complete member, topology, two immutable births and selector digest
   by the tag. A current pair of locations may only be obtained at a
   settled frontier. A continuation that already has locations cannot
   move with the selector. *)
Module RootBinding.
Record pair := Pair { tag : nat; payload : nat; receipt : nat }.
Definition capture (imported : nat) (settled : bool) (current : pair) :=
  if settled && Nat.eqb imported (tag current) then Some current else None.
Definition holds (imported : nat) (settled : bool) (current ticket : pair) :=
  capture imported settled current = Some ticket.

Theorem capture_exact imported settled current ticket :
  holds imported settled current ticket <->
  settled = true /\ imported = tag ticket /\ current = ticket.
Proof.
  unfold holds, capture. split.
  - destruct (settled && Nat.eqb imported (tag current)) eqn:H; [|discriminate].
    apply andb_true_iff in H as [S E]. apply Nat.eqb_eq in E.
    intro A. injection A as A. subst ticket. auto.
  - intros [-> [-> ->]]. now rewrite Nat.eqb_refl.
Qed.
Theorem relocation_separates_tickets t p r p' r' :
  p <> p' \/ r <> r' ->
  capture t true (Pair t p' r') = Some (Pair t p' r') /\
  ~holds t true (Pair t p' r') (Pair t p r).
Proof.
  intro M. split.
  - unfold capture. simpl. now rewrite Nat.eqb_refl.
  - rewrite capture_exact. intros [_ [_ E]]. destruct M; congruence.
Qed.
Theorem no_new_birth imported current :
  imported <> tag current -> forall settled, capture imported settled current = None.
Proof.
  intros E settled. apply Nat.eqb_neq in E. unfold capture.
  now rewrite E, andb_false_r.
Qed.
End RootBinding.
Print Assumptions RootBinding.capture_exact.
Print Assumptions RootBinding.relocation_separates_tickets.
Print Assumptions RootBinding.no_new_birth.

(* The cold scanner already chose a complete root. A disagreement in
   the control copies is not an absent mapping. Only the admitted local
   writer can restore the same choice before lending any read evidence. *)
Module ServingSelection.
Inductive Access := Reader | Writer | FilesystemRepair.
Inductive Route := Guarded | Lend | Refuse.
Definition register (selected : nat) (mode : Access) (split claimed same verified : bool) :=
  if claimed then
    if split then
      match mode with
      | Writer => if same then (if verified then Lend else Refuse, Some selected)
                  else (Refuse, None)
      | _ => (Guarded, None)
      end
    else (Lend, None)
  else (Refuse, None).
Lemma repair_preserves_choice n m s c a v b :
  snd (register n m s c a v) = Some b ->
  m = Writer /\ c = true /\ s = true /\ a = true /\ b = n.
Proof. destruct c, s, m, a; simpl; intuition congruence. Qed.
Lemma dirty_grant n m c a v :
  fst (register n m true c a v) = Lend ->
  m = Writer /\ c = true /\ a = true /\ v = true.
Proof. destruct c, m, a, v; simpl; intuition discriminate. Qed.
Lemma reader_never_repairs n s c a v :
  snd (register n Reader s c a v) = None /\ snd (register n FilesystemRepair s c a v) = None.
Proof. destruct c, s; auto. Qed.
End ServingSelection.
Print Assumptions ServingSelection.repair_preserves_choice.
Print Assumptions ServingSelection.dirty_grant.
Print Assumptions ServingSelection.reader_never_repairs.

(* The worker may record an ID before, during or after a cut. It owns
   neither the proposed withdrawal nor the marker. The authoritative
   inode classification is sampled at settlement, not by the worker. *)
Module MarkerChecks.
Inductive presence := Unloaded | Held | Linked | Gone.
Definition stale (p : presence) :=
  match p with Linked | Gone => true | Held | Unloaded => false end.
Definition reconcile (marked : bool) (p : presence) := marked && negb (stale p).
Record work := { due : list nat; observed : list nat }.
Definition nominate (w : work) id := {| due := id :: due w; observed := observed w |}.
Definition scan (w : work) ids := {| due := due w; observed := observed w ++ ids |}.
Definition abandon (w : work) := {| due := []; observed := observed w |}.
Theorem abort_keeps_later_scans w id later :
  abandon (scan (nominate w id) later) = scan (abandon w) later.
Proof. reflexivity. Qed.
(* Each actual index edit increases the local stamp. Saturation
   disables lending; the unchanged test cannot succeed after ABA. *)
Definition exact_stamp limit grant now := (now <? limit) && (now =? grant).
Theorem changed_cannot_join limit grant edits : 0 < edits ->
  exact_stamp limit grant (Nat.min limit (grant + edits)) = false.
Proof.
  intro H. unfold exact_stamp. apply Bool.andb_false_iff.
  destruct (le_dec limit (grant + edits)).
  - left. apply Nat.ltb_ge. lia.
  - right. apply Nat.eqb_neq. lia.
Qed.
Theorem observation_does_not_spend_grant limit grant w ids : grant < limit ->
  exact_stamp limit grant grant = true /\ due (scan w ids) = due w.
Proof. intros H. split; [unfold exact_stamp; rewrite Nat.eqb_refl, andb_true_r; apply Nat.ltb_lt; exact H | reflexivity]. Qed.
Theorem retained p marked :
  (p = Held \/ p = Unloaded) -> reconcile marked p = marked.
Proof. destruct p, marked; cbn; intuition discriminate. Qed.
Theorem only_selected_stale p : reconcile true p = false <-> p = Linked \/ p = Gone.
Proof. destruct p; cbn; intuition discriminate. Qed.
Theorem once_or_many marked p :
  reconcile (reconcile marked p) p = reconcile marked p.
Proof. destruct marked, p; reflexivity. Qed.
Definition posted (root exact tail retire : bool) (scans : list nat) :=
  let phase := PublishedDependency.accept root true in
  (PublishedDependency.finish phase (exact && tail && negb retire), scans).
Theorem observe_between_completions root exact tail retire scans i :
  posted root exact tail retire (i :: scans) =
  (fst (posted root exact tail retire scans), i :: scans).
Proof. reflexivity. Qed.
Theorem ready_requires_both_and_no_retirement root exact tail retire scans :
  fst (posted root exact tail retire scans) = PublishedDependency.Ready <->
    root = true /\ exact = true /\ tail = true /\ retire = false.
Proof. destruct root, exact, tail, retire; cbn; intuition discriminate. Qed.
End MarkerChecks.
Print Assumptions MarkerChecks.abort_keeps_later_scans.
Print Assumptions MarkerChecks.only_selected_stale.
Print Assumptions MarkerChecks.once_or_many.
Print Assumptions MarkerChecks.observe_between_completions.
Print Assumptions MarkerChecks.ready_requires_both_and_no_retirement.
Print Assumptions MarkerChecks.changed_cannot_join.
Print Assumptions MarkerChecks.observation_does_not_spend_grant.
