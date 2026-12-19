// Both the selected owner and its read-only rehearsal compile the
// 120 s policy. Exercise their pure queue transitions in test builds.
macro_rules! owner_deadlines {
    ($item:item) => {
        $item
    };
}
