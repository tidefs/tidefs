From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* One selected inode range owns these physical references. A row is the
   exact logical map identity, including its birth, not its page's birth.
   Authentication and canonical byte decoding supply the rows to this model. *)
Definition inode := nat.
Definition row := (nat * list nat)%type.
Definition rows := inode -> option row.
Definition replace (before : rows) (target : inode) (after : option row) : rows :=
  fun id => if Nat.eqb id target then after else before id.

Definition range (id : inode) := (id - 1) / 16.
Definition in_range (group : nat) (maps : rows) : rows :=
  fun id => if Nat.eqb (range id) group then maps id else None.

Theorem edit_preserves_sibling before id desired peer :
  peer <> id ->
  in_range (range id) (replace before id desired) peer =
  in_range (range id) before peer.
Proof.
  intro Other. unfold in_range, replace.
  now apply Nat.eqb_neq in Other; rewrite Other.
Qed.

(* Splitting one grown map updates both sources in the same root. An
   ambiguous selection cannot borrow a value from the predecessor. *)
Definition lookup (page standalone : rows) (id : inode) : option row :=
  match page id, standalone id with
  | Some x, None | None, Some x => Some x
  | _, _ => None
  end.

Theorem split_selects_exact_map page standalone id grown :
  lookup (replace page id None) (replace standalone id (Some grown)) id = Some grown.
Proof. unfold lookup, replace. now rewrite Nat.eqb_refl. Qed.

Theorem split_preserves_peer page standalone id grown peer :
  peer <> id ->
  lookup (replace page id None) (replace standalone id (Some grown)) peer =
  lookup page standalone peer.
Proof.
  intro Other. unfold lookup, replace.
  now apply Nat.eqb_neq in Other; rewrite Other.
Qed.

Theorem duplicate_is_refused page standalone id a b :
  page id = Some a -> standalone id = Some b -> lookup page standalone id = None.
Proof. unfold lookup. intros -> ->. reflexivity. Qed.

(* Completion of prepare is not selection. Only a selected, authenticated
   successor can supply a successful lookup; damage does not select old data. *)
Definition recovered (selected authenticated : bool) (before after : rows) : rows :=
  if selected then if authenticated then after else fun _ => None else before.

Theorem prepared_page_is_invisible authenticated before after id :
  recovered false authenticated before after id = before id.
Proof. reflexivity. Qed.

Theorem damaged_selection_does_not_read_old before after id :
  recovered true false before after id = None.
Proof. reflexivity. Qed.

(* The physical identity remains live while any retained view or reader
   can reach that birth. No list entry denotes an unverified late claim. *)
Definition release_ok (successor_durable : bool) (retained : list nat) (birth : nat) :=
  successor_durable && negb (existsb (Nat.eqb birth) retained).

Theorem retained_birth_cannot_retire durable retained birth :
  In birth retained -> release_ok durable retained birth = false.
Proof.
  intros Held. unfold release_ok.
  assert (existsb (Nat.eqb birth) retained = true) as Kept.
  { apply existsb_exists. exists birth. now rewrite Nat.eqb_refl. }
  rewrite Kept. now destruct durable.
Qed.

Theorem unselected_successor_cannot_retire retained birth :
  release_ok false retained birth = false.
Proof. reflexivity. Qed.

(* The raw offline diagnostic checks the newest quorum candidate only.
   Established candidate order and quorum membership are inputs here. *)
Definition offline_check (newest_first : list bool) : bool :=
  match newest_first with
  | newest :: _ => newest
  | [] => true
  end.

Theorem offline_never_passes_a_damaged_head older :
  offline_check (false :: older) = false.
Proof. reflexivity. Qed.

(* Receive has already validated the selected edge bodies. Its destination
   may rebind the outer key and signature but cannot recreate the row groups
   from the flattened in-memory maps without losing selected page identity. *)
Definition page := list (inode * row).
Definition rebind (destination : page -> nat) (selected : list page) :=
  map (fun p => (destination p, p)) selected.

Theorem receive_retains_exact_selected_pages destination selected :
  map snd (rebind destination selected) = selected.
Proof. induction selected; simpl; congruence. Qed.

(* An unlink changes the framing, not the retained rows or their births. *)
Definition remove_member (target : inode) (before : page) : page :=
  filter (fun entry => negb (Nat.eqb (fst entry) target)) before.

Inductive removal_shape := OnlyMember : row -> removal_shape
  | StillGrouped : page -> removal_shape.

Definition select_removal (target : inode) (before : page) : removal_shape :=
  match remove_member target before with
  | [(_, kept)] => OnlyMember kept
  | kept => StillGrouped kept
  end.

Theorem removed_page_keeps_exact_peers before target peer body :
  peer <> target ->
  (In (peer, body) (remove_member target before) <-> In (peer, body) before).
Proof.
  intro Other. unfold remove_member. rewrite filter_In. simpl.
  apply Nat.eqb_neq in Other. now rewrite Other; simpl; tauto.
Qed.

Theorem removed_page_excludes_target before target body :
  ~ In (target, body) (remove_member target before).
Proof.
  unfold remove_member. rewrite filter_In. simpl.
  now rewrite Nat.eqb_refl.
Qed.

Theorem two_member_page_collapses_without_rebirth target peer removed kept :
  peer <> target ->
  select_removal target [(target, removed); (peer, kept)] = OnlyMember kept /\
  select_removal target [(peer, kept); (target, removed)] = OnlyMember kept.
Proof.
  intro Other. apply Nat.eqb_neq in Other.
  unfold select_removal, remove_member. simpl. now rewrite Nat.eqb_refl, Other.
Qed.

(* An object and receipt must both be in the predecessor prefix and older
   than the selected source page. Bytes and receipt validity are separate
   evidence; sequence arithmetic does not authenticate a replacement. *)
Definition reuse_prefix (object receipt page first : nat) : bool :=
  (object <? receipt) && (receipt <? page) && (receipt <? first).

Theorem reuse_cannot_borrow_a_prepared_receipt object receipt page first :
  first <= receipt -> reuse_prefix object receipt page first = false.
Proof.
  intro Late. unfold reuse_prefix. apply Nat.ltb_ge in Late.
  now rewrite Late, andb_false_r.
Qed.

Theorem reuse_cannot_borrow_a_pair_newer_than_the_page object receipt page first :
  page <= receipt -> reuse_prefix object receipt page first = false.
Proof.
  intro Late. unfold reuse_prefix. apply Nat.ltb_ge in Late.
  now rewrite Late, andb_false_r.
Qed.

Theorem valid_pair_is_independent_of_later_staging object receipt page first :
  object < receipt -> receipt < page -> page <= first ->
  reuse_prefix object receipt page first = true.
Proof.
  intros Ordered Anchored Cut.
  assert (receipt < first) as Old by (eapply Nat.lt_le_trans; eassumption).
  unfold reuse_prefix. now apply Nat.ltb_lt in Ordered, Anchored, Old; rewrite Ordered, Anchored, Old.
Qed.
